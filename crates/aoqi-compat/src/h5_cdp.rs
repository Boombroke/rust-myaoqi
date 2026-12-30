//! 零第三方依赖（仅 `std`）的阻塞式 Chrome DevTools Protocol 客户端与 H5 桥接脚本。
//!
//! 负责三件事：建立 loopback WebSocket 连接（RFC 6455 掩码客户端帧）、
//! 按请求 id 收发 JSON-RPC 消息、从 Edge/Chrome 的 `/json/list` 选择 H5 页面目标。
//!
//! # 返回值约定
//!
//! * [`CdpClient::call`] 返回**完整的原始 JSON-RPC 响应文本**
//!   （形如 `{"id":1,"result":{...}}`）；CDP 的 `error` 成员会转成 `io::Error`。
//! * [`CdpClient::call_result`] 返回上述响应中 `result` 成员的 JSON 文本
//!   （由内置 JSON 解析器重新序列化，对象键按字典序）。
//! * [`CdpClient::evaluate_json`] 在 `Runtime.evaluate` 的远程值带 `value` 时：
//!   若它是字符串则**原样返回字符串内容**（不加 JSON 引号）；对象/数组返回紧凑 JSON 文本；
//!   数字/布尔返回对应 JSON 文本；`null` 与 `undefined` 返回 `"null"`。
//!   出现 `exceptionDetails` 时返回 `io::Error`。
//! * [`CdpClient::evaluate`] 返回带类型的 [`EvalValue`]，可区分 `Undefined` 与 `Null`。
//!
//! # 限制
//!
//! * 仅支持 `ws://127.0.0.1:...` / `ws://localhost:...` / `ws://[::1]:...`，不支持 `wss://`。
//! * 默认连接/读写超时 5s/10s；超时返回 `io::ErrorKind::TimedOut`。超时或协议错误后连接不可复用。
//! * 单条消息（含分片重组）上限 64 MiB；不投递 CDP 事件（`call` 等待响应时忽略事件）。
//! * 不支持 WebSocket 扩展、协商子协议、压缩、服务端主动请求或并发在途请求。

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Embedded H5 CDP fallback bridge script (`h5/bridge.js`).
pub const H5_BRIDGE_JS: &str = include_str!("../../../h5/bridge.js");

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024;
const MAX_HTTP_HEADER_SIZE: usize = 64 * 1024;
const MAX_HTTP_BODY_SIZE: usize = 8 * 1024 * 1024;
const MAX_HTTP_RAW_SIZE: usize = MAX_HTTP_BODY_SIZE + MAX_HTTP_HEADER_SIZE + 1024 * 1024;
const MAX_JSON_DEPTH: usize = 128;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const PREFERRED_PAGE_URL_MARKER: &str = "aoqi.100bt.com/h5";

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// `Runtime.evaluate`（`returnByValue = true`）结果的轻量、无 serde 表示。
#[derive(Debug, Clone, PartialEq)]
pub enum EvalValue {
    /// `undefined`（没有 `value` 字段）。
    Undefined,
    /// `null`。
    Null,
    Bool(bool),
    Number(f64),
    /// 字符串；`evaluate_json` 对它原样透传，不加 JSON 引号。
    String(String),
    /// 对象/数组，序列化为紧凑 JSON 文本。
    Json(String),
    /// 无法按值序列化的远程值，例如函数、Symbol、BigInt、NaN/Infinity。
    Unserializable {
        type_name: String,
        description: Option<String>,
    },
}

impl EvalValue {
    /// 仅当值为字符串时返回其内容。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            EvalValue::String(s) => Some(s),
            _ => None,
        }
    }

    /// 仅当值为布尔时返回。
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            EvalValue::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// 仅当值为数字时返回。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            EvalValue::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// `null` 或 `undefined`。
    pub fn is_nullish(&self) -> bool {
        matches!(self, EvalValue::Null | EvalValue::Undefined)
    }
}

/// `/json/list` 中的一个 `type == "page"` 目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetInfo {
    pub id: String,
    pub title: String,
    pub url: String,
    pub ws_url: String,
}

/// 阻塞式 CDP WebSocket 客户端。不是 `Sync`；跨线程移动由上层负责。
pub struct CdpClient {
    reader: BufReader<TcpStream>,
    next_id: u64,
    closed: bool,
}

impl CdpClient {
    /// 连接 `ws://127.0.0.1:<port>/devtools/page/<id>`（或 `/devtools/browser/<id>`）。
    ///
    /// 完成 HTTP Upgrade 握手；默认读/写超时均为 10 秒，连接超时 5 秒。
    pub fn connect_ws_url(url: &str) -> io::Result<Self> {
        let target = WsUrl::parse(url)?;
        let addr = target.socket_addr()?;
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|e| io::Error::new(e.kind(), format!("failed to connect to {addr}: {e}")))?;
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

    /// 调整后续读操作的超时（`None` 表示永不超时，不建议）。
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.reader.get_mut().set_read_timeout(timeout)
    }

    /// 调整后续写操作的超时（`None` 表示永不超时，不建议）。
    pub fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.reader.get_mut().set_write_timeout(timeout)
    }

    /// 发送一个 JSON-RPC 请求并等待同 id 响应。
    ///
    /// `params_json` 必须是合法 JSON 对象（如 `"{}"`）。返回完整原始响应文本
    /// `{"id":N,"result":...}`；若 CDP 返回 `error`，则返回包含 code/message/data 的
    /// `io::ErrorKind::Other`。等待期间收到的通知事件被忽略，ping 自动回 pong。
    pub fn call(&mut self, method: &str, params_json: &str) -> io::Result<String> {
        let (raw, _) = self.call_inner(method, params_json)?;
        Ok(raw)
    }

    /// 同 [`CdpClient::call`]，但只返回 `result` 成员的 JSON 文本（重新序列化）。
    pub fn call_result(&mut self, method: &str, params_json: &str) -> io::Result<String> {
        let (_, result) = self.call_inner(method, params_json)?;
        Ok(result.to_json_string())
    }

    /// 执行 `Runtime.evaluate`（`awaitPromise=true`, `returnByValue=true`）。
    ///
    /// `exceptionDetails` 转成错误；`undefined` 映射为 [`EvalValue::Undefined`]。
    pub fn evaluate(&mut self, expression: &str) -> io::Result<EvalValue> {
        let params = runtime_evaluate_params(expression);
        let (_, result) = self.call_inner("Runtime.evaluate", &params)?;
        eval_value_from_result(&result)
    }

    /// 执行 `Runtime.evaluate` 并把结果编码为 JSON 文本。
    ///
    /// 字符串 `result.value` 原样返回（不加引号）；对象/数组返回紧凑 JSON 文本；
    /// 数字/布尔返回 JSON 字面量；`null`、`undefined` 返回 `"null"`。
    /// 出现 `exceptionDetails` 或结果不是可 JSON 化的值时返回 `io::Error`。
    pub fn evaluate_json(&mut self, expression: &str) -> io::Result<String> {
        let value = self.evaluate(expression)?;
        eval_value_to_json_text(&value)
    }

    /// 注入内置 `H5_BRIDGE_JS`（`window.__AOQI_RUST__`）并返回健康快照 JSON 文本。
    pub fn install_h5_bridge(&mut self) -> io::Result<String> {
        self.evaluate_json(H5_BRIDGE_JS)
    }

    /// `Page.navigate` 便捷封装，返回 `result` JSON 文本。
    pub fn navigate(&mut self, url: &str) -> io::Result<String> {
        let params = format!("{{\"url\":{}}}", json_quote(url));
        self.call_result("Page.navigate", &params)
    }

    /// `Page.reload` 便捷封装，返回 `result` JSON 文本。
    pub fn reload(&mut self) -> io::Result<String> {
        self.call_result("Page.reload", "{}")
    }

    /// 发送一个正常关闭帧（1000）。不等待对端 close 回包。
    pub fn close(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        let result = self.send_frame(OP_CLOSE, &1000u16.to_be_bytes());
        self.closed = true;
        result
    }

    fn call_inner(&mut self, method: &str, params_json: &str) -> io::Result<(String, Json)> {
        if method.is_empty() {
            return Err(invalid_input("CDP method must not be empty"));
        }
        let params = validate_params(params_json)?;
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::Other, "CDP request id space exhausted")
        })?;
        let request = format!(
            "{{\"id\":{},\"method\":{},\"params\":{}}}",
            id,
            json_quote(method),
            params
        );
        self.send_text(&request)?;
        loop {
            let text = self.read_text_message()?;
            let response = match Json::parse(&text) {
                Ok(response) => response,
                Err(err) => {
                    // 已完整收到一帧但内容不是 JSON：对端协议异常，不再复用连接。
                    self.closed = true;
                    return Err(invalid_data(format!("CDP sent invalid JSON: {err}")));
                }
            };
            let matches_id = response
                .get("id")
                .and_then(Json::as_f64)
                .map(|v| v == id as f64)
                .unwrap_or(false);
            if !matches_id {
                continue;
            }
            if let Some(error) = response.get("error") {
                return Err(format_cdp_error(method, error));
            }
            let result = response.get("result").cloned().ok_or_else(|| {
                invalid_data(format!(
                    "CDP response id {id} for {method} has neither result nor error"
                ))
            })?;
            return Ok((text, result));
        }
    }

    fn send_text(&mut self, text: &str) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "WebSocket is closed",
            ));
        }
        let result = self.send_frame(OP_TEXT, text.as_bytes());
        if result.is_err() {
            self.closed = true;
        }
        result
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let frame = encode_client_frame(opcode, payload);
        let stream = self.reader.get_mut();
        stream.write_all(&frame).map_err(map_timeout)?;
        stream.flush().map_err(map_timeout)
    }

    fn read_text_message(&mut self) -> io::Result<String> {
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
                    let err = close_frame_error(&frame.payload);
                    let _ = self.send_frame(OP_CLOSE, &frame.payload);
                    self.closed = true;
                    return Err(err);
                }
                OP_TEXT | OP_BINARY => {
                    if fragmented.is_some() {
                        self.closed = true;
                        return Err(protocol_error(
                            "received a new data frame before the fragmented message finished",
                        ));
                    }
                    if frame.fin {
                        if frame.opcode == OP_TEXT {
                            return finish_text(frame.payload).map_err(|err| {
                                self.closed = true;
                                err
                            });
                        }
                        // 完整二进制消息：忽略，继续等目标响应。
                    } else {
                        fragmented = Some((frame.opcode, frame.payload));
                    }
                }
                OP_CONTINUATION => {
                    let finished = match fragmented.as_mut() {
                        Some((opcode, buffer)) => {
                            if buffer.len().saturating_add(frame.payload.len()) > MAX_MESSAGE_SIZE {
                                self.closed = true;
                                return Err(invalid_data(format!(
                                    "fragmented WebSocket message exceeds {MAX_MESSAGE_SIZE} bytes"
                                )));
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
                            return Err(protocol_error(
                                "received a continuation frame with no message in progress",
                            ));
                        }
                    };
                    if let Some(is_text) = finished {
                        let (_, payload) = match fragmented.take() {
                            Some(value) => value,
                            None => {
                                self.closed = true;
                                return Err(protocol_error("fragmented message state was lost"));
                            }
                        };
                        if is_text {
                            return finish_text(payload).map_err(|err| {
                                self.closed = true;
                                err
                            });
                        }
                    }
                }
                _ => {
                    self.closed = true;
                    return Err(protocol_error("unsupported WebSocket opcode"));
                }
            }
        }
    }
}

fn finish_text(payload: Vec<u8>) -> io::Result<String> {
    String::from_utf8(payload)
        .map_err(|_| invalid_data("WebSocket text message is not valid UTF-8"))
}

fn runtime_evaluate_params(expression: &str) -> String {
    format!(
        "{{\"expression\":{},\"awaitPromise\":true,\"returnByValue\":true}}",
        json_quote(expression)
    )
}

fn validate_params(params_json: &str) -> io::Result<&str> {
    let trimmed = params_json.trim();
    if trimmed.is_empty() {
        return Err(invalid_input(
            "params_json must be a JSON object, for example \"{}\"",
        ));
    }
    match Json::parse(trimmed) {
        Ok(Json::Object(_)) => Ok(trimmed),
        Ok(_) => Err(invalid_input("params_json must be a JSON object")),
        Err(err) => Err(invalid_input(format!("invalid params_json: {err}"))),
    }
}

fn format_cdp_error(method: &str, error: &Json) -> io::Error {
    let code = error
        .get("code")
        .and_then(Json::as_f64)
        .map(json_number_text)
        .unwrap_or_else(|| "unknown".to_string());
    let message = error
        .get("message")
        .and_then(Json::as_str)
        .unwrap_or("unknown CDP error");
    let mut text = format!("CDP error for {method}: [{code}] {message}");
    if let Some(data) = error.get("data") {
        let data_text = match data {
            Json::String(s) => s.clone(),
            other => other.to_json_string(),
        };
        if !data_text.is_empty() {
            text.push_str(" (data: ");
            text.push_str(&data_text);
            text.push(')');
        }
    }
    io::Error::new(io::ErrorKind::Other, text)
}

fn eval_exception_error(details: &Json) -> io::Error {
    let text = details
        .get("text")
        .and_then(Json::as_str)
        .unwrap_or("Uncaught exception");
    let mut message = format!("JavaScript exception: {text}");
    if let Some(exception) = details.get("exception") {
        let description = exception
            .get("description")
            .and_then(Json::as_str)
            .or_else(|| exception.get("value").and_then(Json::as_str));
        if let Some(description) = description {
            if !description.is_empty() {
                message.push_str(": ");
                message.push_str(description);
            }
        }
    }
    let line = details.get("lineNumber").and_then(Json::as_f64);
    let column = details.get("columnNumber").and_then(Json::as_f64);
    if let (Some(line), Some(column)) = (line, column) {
        message.push_str(&format!(
            " (lineNumber {}, columnNumber {})",
            json_number_text(line),
            json_number_text(column)
        ));
    }
    io::Error::new(io::ErrorKind::Other, message)
}

fn eval_value_from_result(result: &Json) -> io::Result<EvalValue> {
    if let Some(details) = result.get("exceptionDetails") {
        if !matches!(details, Json::Null) {
            return Err(eval_exception_error(details));
        }
    }
    let remote = result
        .get("result")
        .ok_or_else(|| invalid_data("Runtime.evaluate response is missing result.result"))?;
    let type_name = remote.get("type").and_then(Json::as_str).ok_or_else(|| {
        invalid_data("Runtime.evaluate result.result is missing string field type")
    })?;
    if let Some(value) = remote.get("value") {
        return Ok(match value {
            Json::Null => EvalValue::Null,
            Json::Bool(value) => EvalValue::Bool(*value),
            Json::Number(value) => EvalValue::Number(*value),
            Json::String(value) => EvalValue::String(value.clone()),
            Json::Array(_) | Json::Object(_) => EvalValue::Json(value.to_json_string()),
        });
    }
    if type_name == "undefined" {
        return Ok(EvalValue::Undefined);
    }
    let description = remote
        .get("description")
        .and_then(Json::as_str)
        .or_else(|| remote.get("unserializableValue").and_then(Json::as_str))
        .map(str::to_string);
    Ok(EvalValue::Unserializable {
        type_name: type_name.to_string(),
        description,
    })
}

fn eval_value_to_json_text(value: &EvalValue) -> io::Result<String> {
    match value {
        EvalValue::Undefined | EvalValue::Null => Ok("null".to_string()),
        EvalValue::Bool(value) => Ok(if *value { "true" } else { "false" }.to_string()),
        EvalValue::Number(value) => {
            if value.is_finite() {
                Ok(json_number_text(*value))
            } else {
                Err(invalid_data(format!(
                    "Runtime.evaluate returned non-finite number {value}"
                )))
            }
        }
        EvalValue::String(value) | EvalValue::Json(value) => Ok(value.clone()),
        EvalValue::Unserializable {
            type_name,
            description,
        } => {
            let mut message = format!("Runtime.evaluate returned a non-JSON {type_name} value");
            if let Some(description) = description {
                message.push_str(": ");
                message.push_str(description);
            }
            Err(invalid_data(message))
        }
    }
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn protocol_error(message: impl AsRef<str>) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("WebSocket protocol error: {}", message.as_ref()),
    )
}

fn map_timeout(err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::WouldBlock {
        io::Error::new(io::ErrorKind::TimedOut, format!("I/O timed out: {err}"))
    } else {
        err
    }
}

// ---------------------------------------------------------------------------
// WebSocket URL / handshake / framing
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct WsUrl {
    host: String,
    port: u16,
    path: String,
    host_header: String,
}

impl WsUrl {
    fn parse(url: &str) -> io::Result<Self> {
        let rest = url.strip_prefix("ws://").ok_or_else(|| {
            invalid_input(format!(
                "unsupported WebSocket URL {url:?}: only ws://127.0.0.1:<port>/... is supported"
            ))
        })?;
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        if authority.is_empty() {
            return Err(invalid_input("WebSocket URL has an empty authority"));
        }
        if path.bytes().any(|b| b <= 0x20 || b >= 0x7f || b == b'#') {
            return Err(invalid_input(
                "WebSocket URL path contains whitespace, control, non-ASCII, or '#' characters",
            ));
        }

        let (host, port_text) = if let Some(stripped) = authority.strip_prefix('[') {
            let end = stripped
                .find(']')
                .ok_or_else(|| invalid_input("unterminated IPv6 host in WebSocket URL"))?;
            let host = format!("[{}]", &stripped[..end]);
            let after = &stripped[end + 1..];
            let port = if after.is_empty() {
                None
            } else if let Some(port) = after.strip_prefix(':') {
                Some(port)
            } else {
                return Err(invalid_input("invalid characters after IPv6 host"));
            };
            (host, port)
        } else {
            let mut parts = authority.split(':');
            let host = parts.next().unwrap_or("");
            let port = parts.next();
            if parts.next().is_some() {
                return Err(invalid_input("invalid host:port in WebSocket URL"));
            }
            (host.to_string(), port)
        };
        if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
            return Err(invalid_input(format!(
                "unsupported WebSocket host {host:?}: only loopback (127.0.0.1, localhost, [::1]) is allowed"
            )));
        }
        let port = match port_text {
            None => 80u16,
            Some(text) => {
                if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid_input(format!(
                        "invalid port {text:?} in WebSocket URL"
                    )));
                }
                let port: u16 = text.parse().map_err(|_| {
                    invalid_input(format!("invalid port {text:?} in WebSocket URL"))
                })?;
                if port == 0 {
                    return Err(invalid_input("WebSocket URL port must not be 0"));
                }
                port
            }
        };
        let host_header = format!("{host}:{port}");
        Ok(Self {
            host,
            port,
            path: path.to_string(),
            host_header,
        })
    }

    fn socket_addr(&self) -> io::Result<SocketAddr> {
        match self.host.as_str() {
            "127.0.0.1" | "localhost" => Ok(SocketAddr::from(([127, 0, 0, 1], self.port))),
            "[::1]" => Ok(SocketAddr::from((Ipv6Addr::LOCALHOST, self.port))),
            other => Err(invalid_input(format!(
                "unsupported WebSocket host {other:?}"
            ))),
        }
    }
}

fn generate_ws_key() -> String {
    let mut nonce = [0u8; 16];
    fill_pseudorandom(&mut nonce);
    base64_encode(&nonce)
}

fn ws_handshake(reader: &mut BufReader<TcpStream>, target: &WsUrl) -> io::Result<()> {
    let key = generate_ws_key();
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        target.path, target.host_header, key
    );
    let stream = reader.get_mut();
    stream.write_all(request.as_bytes()).map_err(map_timeout)?;
    stream.flush().map_err(map_timeout)?;
    let head_bytes =
        read_http_header_block(reader, MAX_HTTP_HEADER_SIZE, "WebSocket handshake response")?;
    let head = std::str::from_utf8(&head_bytes)
        .map_err(|_| invalid_data("WebSocket handshake response is not valid UTF-8"))?;
    parse_ws_handshake(head, &key)
}

fn read_http_header_block<R: BufRead>(
    reader: &mut R,
    limit: usize,
    context: &str,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut line = Vec::new();
        let read = reader.read_until(b'\n', &mut line).map_err(map_timeout)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("connection closed while reading {context}"),
            ));
        }
        if out.len().saturating_add(line.len()) > limit {
            return Err(invalid_data(format!("{context} exceeds {limit} bytes")));
        }
        let is_end = line == b"\r\n" || line == b"\n";
        out.extend_from_slice(&line);
        if is_end {
            return Ok(out);
        }
    }
}

fn parse_ws_handshake(head: &str, key: &str) -> io::Result<()> {
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("").trim();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let status = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") || status != "101" {
        return Err(invalid_data(format!(
            "WebSocket handshake failed: expected HTTP 101, got {status_line:?}"
        )));
    }
    let mut accept: Option<&str> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("sec-websocket-accept") {
            accept = Some(value.trim());
        }
    }
    if let Some(got) = accept {
        let expected = websocket_accept(key);
        if got != expected {
            return Err(invalid_data(format!(
                "WebSocket handshake failed: Sec-WebSocket-Accept mismatch (got {got:?}, expected {expected:?})"
            )));
        }
    }
    Ok(())
}

fn websocket_accept(key: &str) -> String {
    let mut input = Vec::with_capacity(key.trim().len() + WS_GUID.len());
    input.extend_from_slice(key.trim().as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    base64_encode(&sha1(&input))
}

fn fill_pseudorandom(out: &mut [u8]) {
    static RANDOM_COUNTER: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let nanos = now.as_nanos();
    let mut state = (nanos as u64) ^ ((nanos >> 64) as u64).rotate_left(17);
    let counter = RANDOM_COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    let stack_marker: u64 = 0;
    state ^= (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    state ^= counter.rotate_left(23);
    state ^= (&stack_marker as *const u64 as usize as u64).rotate_left(7);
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

#[derive(Debug)]
struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn encode_client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut mask = [0u8; 4];
    fill_pseudorandom(&mut mask);
    encode_frame_with_mask(opcode, payload, mask)
}

fn encode_frame_with_mask(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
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
    out.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index & 3]),
    );
    out
}

fn read_exact_context<R: Read>(reader: &mut R, buf: &mut [u8], context: &str) -> io::Result<()> {
    reader.read_exact(buf).map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("connection closed while reading {context}"),
            )
        } else {
            err
        }
    })
}

/// 读取并解码一帧。客户端收到的服务端帧通常不带 mask；带 mask 的帧也兼容解掩码。
fn read_frame<R: Read>(reader: &mut R) -> io::Result<Frame> {
    let mut header = [0u8; 2];
    read_exact_context(reader, &mut header, "WebSocket frame header")?;
    let fin = header[0] & 0x80 != 0;
    let rsv = header[0] & 0x70;
    let opcode = header[0] & 0x0f;
    let masked = header[1] & 0x80 != 0;
    let len7 = header[1] & 0x7f;
    if rsv != 0 {
        return Err(protocol_error(format!(
            "reserved bits are set (0x{rsv:02x}) but no extension was negotiated"
        )));
    }
    if !matches!(
        opcode,
        OP_CONTINUATION | OP_TEXT | OP_BINARY | OP_CLOSE | OP_PING | OP_PONG
    ) {
        return Err(protocol_error(format!("unknown opcode 0x{opcode:x}")));
    }
    if opcode & 0x08 != 0 && len7 > 125 {
        return Err(protocol_error("control frame payload exceeds 125 bytes"));
    }
    let length = match len7 {
        0..=125 => len7 as u64,
        126 => {
            let mut bytes = [0u8; 2];
            read_exact_context(reader, &mut bytes, "WebSocket 16-bit length")?;
            let length = u16::from_be_bytes(bytes) as u64;
            if length < 126 {
                return Err(protocol_error("non-minimal 16-bit payload length"));
            }
            length
        }
        127 => {
            let mut bytes = [0u8; 8];
            read_exact_context(reader, &mut bytes, "WebSocket 64-bit length")?;
            let length = u64::from_be_bytes(bytes);
            if length & (1u64 << 63) != 0 {
                return Err(protocol_error(
                    "64-bit payload length has the most significant bit set",
                ));
            }
            if length <= 0xffff {
                return Err(protocol_error("non-minimal 64-bit payload length"));
            }
            length
        }
        _ => unreachable!(),
    };
    if opcode & 0x08 != 0 && (!fin || length > 125) {
        return Err(protocol_error(
            "control frames must be final and carry at most 125 bytes",
        ));
    }
    let length = usize::try_from(length)
        .map_err(|_| protocol_error("payload length does not fit in usize"))?;
    if length > MAX_MESSAGE_SIZE {
        return Err(invalid_data(format!(
            "WebSocket frame payload of {length} bytes exceeds the {MAX_MESSAGE_SIZE}-byte limit"
        )));
    }
    let mask = if masked {
        let mut key = [0u8; 4];
        read_exact_context(reader, &mut key, "WebSocket mask key")?;
        Some(key)
    } else {
        None
    };
    let mut payload = vec![0u8; length];
    if length > 0 {
        read_exact_context(reader, &mut payload, "WebSocket payload")?;
    }
    if let Some(mask) = mask {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index & 3];
        }
    }
    Ok(Frame {
        fin,
        opcode,
        payload,
    })
}

fn close_frame_error(payload: &[u8]) -> io::Error {
    if payload.len() == 1 {
        return protocol_error("close frame payload must be empty or at least 2 bytes");
    }
    if payload.len() >= 2 {
        let code = u16::from_be_bytes([payload[0], payload[1]]);
        let reason = String::from_utf8_lossy(&payload[2..]);
        if reason.is_empty() {
            io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("WebSocket closed by peer (code {code})"),
            )
        } else {
            io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("WebSocket closed by peer (code {code}): {reason}"),
            )
        }
    } else {
        io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "WebSocket closed by peer (no status code)",
        )
    }
}

// ---------------------------------------------------------------------------
// DevTools HTTP discovery (/json/list)
// ---------------------------------------------------------------------------

/// 查询 `127.0.0.1:<port>/json/list`，返回选中的 page 目标（含调试 WebSocket URL）。
///
/// 选择规则：优先 `type == "page"` 且 `url` 包含 `aoqi.100bt.com/h5` 的目标；
/// 否则取第一个带 `webSocketDebuggerUrl` 的 page。找不到返回 `ErrorKind::NotFound`。
pub fn find_page_target(port: u16) -> io::Result<TargetInfo> {
    let body = fetch_json_list(port)?;
    let targets = parse_targets(&body)?;
    choose_page_target(targets, port)
}

fn choose_page_target(targets: Vec<TargetInfo>, port: u16) -> io::Result<TargetInfo> {
    if let Some(target) = targets
        .iter()
        .find(|target| target.url.contains(PREFERRED_PAGE_URL_MARKER))
    {
        return Ok(target.clone());
    }
    targets.into_iter().next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no page target with webSocketDebuggerUrl found on 127.0.0.1:{port}"),
        )
    })
}

/// 同 [`find_page_target`]，只返回 `webSocketDebuggerUrl`，可直接交给
/// [`CdpClient::connect_ws_url`]。
pub fn find_page_ws(port: u16) -> io::Result<String> {
    Ok(find_page_target(port)?.ws_url)
}

fn fetch_json_list(port: u16) -> io::Result<String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("failed to connect to {addr} for /json/list: {err}"),
        )
    })?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let request = format!(
        "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(map_timeout)?;
    stream.flush().map_err(map_timeout)?;

    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if raw.len().saturating_add(read) > MAX_HTTP_RAW_SIZE {
                    return Err(invalid_data(format!(
                        "/json/list response exceeds {MAX_HTTP_RAW_SIZE} bytes"
                    )));
                }
                raw.extend_from_slice(&buffer[..read]);
                if http_response_is_complete(&raw)? {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(map_timeout(err)),
        }
    }
    let body = parse_http_response(&raw)?;
    String::from_utf8(body).map_err(|_| invalid_data("/json/list body is not valid UTF-8"))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn http_response_is_complete(raw: &[u8]) -> io::Result<bool> {
    let (header_end, separator_len) = if let Some(index) = find_subslice(raw, b"\r\n\r\n") {
        (index, 4)
    } else if let Some(index) = find_subslice(raw, b"\n\n") {
        (index, 2)
    } else {
        return Ok(false);
    };
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| invalid_data("HTTP response headers are not valid UTF-8"))?;
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in head.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(value.parse::<usize>().map_err(|_| {
                invalid_data(format!("invalid Content-Length header value: {value:?}"))
            })?);
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value
                .split(',')
                .any(|coding| coding.trim().eq_ignore_ascii_case("chunked"))
        {
            chunked = true;
        }
    }
    let body = &raw[header_end + separator_len..];
    if chunked {
        return chunked_body_complete(body);
    }
    if let Some(length) = content_length {
        if length > MAX_HTTP_BODY_SIZE {
            return Err(invalid_data(format!(
                "HTTP body of {length} bytes exceeds the {MAX_HTTP_BODY_SIZE}-byte limit"
            )));
        }
        return Ok(body.len() >= length);
    }
    Ok(false)
}

fn chunked_body_complete(mut data: &[u8]) -> io::Result<bool> {
    loop {
        let Some(line_end) = find_subslice(data, b"\r\n") else {
            return Ok(false);
        };
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| invalid_data("chunk-size line is not valid ASCII/UTF-8"))?;
        let size_text = line.split(';').next().unwrap_or("").trim();
        if size_text.is_empty() {
            return Err(invalid_data(
                "chunked body contains an empty chunk-size line",
            ));
        }
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| invalid_data(format!("invalid chunk size {size_text:?}")))?;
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
            return Err(invalid_data(
                "chunked HTTP body is missing the CRLF after chunk data",
            ));
        }
        data = &data[size + 2..];
    }
}

fn parse_http_response(raw: &[u8]) -> io::Result<Vec<u8>> {
    let (header_end, separator_len) = if let Some(index) = find_subslice(raw, b"\r\n\r\n") {
        (index, 4)
    } else if let Some(index) = find_subslice(raw, b"\n\n") {
        (index, 2)
    } else {
        return Err(invalid_data(
            "HTTP response is missing its header terminator",
        ));
    };
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| invalid_data("HTTP response headers are not valid UTF-8"))?;
    let body = &raw[header_end + separator_len..];
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("").trim();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let status_text = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(invalid_data(format!(
            "invalid HTTP status line: {status_line:?}"
        )));
    }
    let status: u16 = status_text.parse().map_err(|_| {
        invalid_data(format!(
            "invalid HTTP status code in status line: {status_line:?}"
        ))
    })?;
    if status != 200 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("DevTools HTTP endpoint returned {status_line}"),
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
            content_length = Some(value.parse::<usize>().map_err(|_| {
                invalid_data(format!("invalid Content-Length header value: {value:?}"))
            })?);
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value
                .split(',')
                .any(|coding| coding.trim().eq_ignore_ascii_case("chunked"))
        {
            chunked = true;
        }
    }
    if chunked {
        return decode_chunked(body);
    }
    if let Some(length) = content_length {
        if length > MAX_HTTP_BODY_SIZE {
            return Err(invalid_data(format!(
                "HTTP body of {length} bytes exceeds the {MAX_HTTP_BODY_SIZE}-byte limit"
            )));
        }
        if body.len() < length {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "HTTP body is truncated: got {} of {length} bytes",
                    body.len()
                ),
            ));
        }
        return Ok(body[..length].to_vec());
    }
    if body.len() > MAX_HTTP_BODY_SIZE {
        return Err(invalid_data(format!(
            "HTTP body exceeds the {MAX_HTTP_BODY_SIZE}-byte limit"
        )));
    }
    Ok(body.to_vec())
}

fn decode_chunked(mut data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_subslice(data, b"\r\n").ok_or_else(|| {
            invalid_data("chunked body is missing the CRLF after a chunk-size line")
        })?;
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| invalid_data("chunk-size line is not valid ASCII/UTF-8"))?;
        let size_text = line.split(';').next().unwrap_or("").trim();
        if size_text.is_empty() {
            return Err(invalid_data(
                "chunked body contains an empty chunk-size line",
            ));
        }
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| invalid_data(format!("invalid chunk size {size_text:?}")))?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let new_len = out
            .len()
            .checked_add(size)
            .ok_or_else(|| invalid_data("chunked body length overflow"))?;
        if new_len > MAX_HTTP_BODY_SIZE {
            return Err(invalid_data(format!(
                "chunked HTTP body exceeds the {MAX_HTTP_BODY_SIZE}-byte limit"
            )));
        }
        if size > data.len() || data.len() - size < 2 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "chunked HTTP body is truncated",
            ));
        }
        out.extend_from_slice(&data[..size]);
        if &data[size..size + 2] != b"\r\n" {
            return Err(invalid_data(
                "chunked HTTP body is missing the CRLF after chunk data",
            ));
        }
        data = &data[size + 2..];
    }
}

fn parse_targets(body: &str) -> io::Result<Vec<TargetInfo>> {
    let value = Json::parse(body)
        .map_err(|err| invalid_data(format!("/json/list returned invalid JSON: {err}")))?;
    let entries = value
        .as_array()
        .ok_or_else(|| invalid_data("/json/list response is not a JSON array"))?;
    let mut targets = Vec::new();
    for entry in entries {
        let Some(object) = entry.as_object() else {
            continue;
        };
        if object.get("type").and_then(Json::as_str) != Some("page") {
            continue;
        }
        let Some(ws_url) = object
            .get("webSocketDebuggerUrl")
            .and_then(Json::as_str)
            .filter(|url| !url.is_empty())
        else {
            continue;
        };
        let text_field = |name: &str| {
            object
                .get(name)
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string()
        };
        targets.push(TargetInfo {
            id: text_field("id"),
            title: text_field("title"),
            url: text_field("url"),
            ws_url: ws_url.to_string(),
        });
    }
    Ok(targets)
}

// ---------------------------------------------------------------------------
// Base64 / SHA-1 (handshake only; no cryptographic secrecy is claimed)
// ---------------------------------------------------------------------------

const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_TABLE[((n >> 18) & 63) as usize] as char);
        out.push(BASE64_TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            BASE64_TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64_TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = Vec::with_capacity(data.len() + 72);
    message.extend_from_slice(data);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (index, word) in w.iter_mut().take(16).enumerate() {
            let offset = index * 4;
            *word = u32::from_be_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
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
                .wrapping_add(*word);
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
    for (index, word) in h.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

// ---------------------------------------------------------------------------
// Zero-dependency JSON parser / serializer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

impl Json {
    fn parse(text: &str) -> Result<Self, String> {
        let mut parser = JsonParser {
            bytes: text.as_bytes(),
            pos: 0,
            depth: 0,
        };
        parser.skip_ws();
        let value = parser.parse_value()?;
        parser.skip_ws();
        if parser.pos != parser.bytes.len() {
            return Err(format!(
                "trailing characters after JSON value at byte {}",
                parser.pos
            ));
        }
        Ok(value)
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(map) => map.get(key),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(value) => Some(value),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(value) => Some(*value),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(values) => Some(values),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&BTreeMap<String, Json>> {
        match self {
            Json::Object(map) => Some(map),
            _ => None,
        }
    }

    fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Json::Number(value) => out.push_str(&json_number_text(*value)),
            Json::String(value) => {
                out.push('"');
                push_json_escaped(out, value);
                out.push('"');
            }
            Json::Array(values) => {
                out.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    value.write_json(out);
                }
                out.push(']');
            }
            Json::Object(map) => {
                out.push('{');
                for (index, (key, value)) in map.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    push_json_escaped(out, key);
                    out.push_str("\":");
                    value.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

fn json_number_text(value: f64) -> String {
    if value.is_finite() {
        value.to_string()
    } else {
        "null".to_string()
    }
}

fn push_json_escaped(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
}

fn json_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    push_json_escaped(&mut out, value);
    out.push('"');
    out
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        let byte = self
            .peek()
            .ok_or_else(|| "unexpected end of JSON input".to_string())?;
        match byte {
            b'n' => {
                self.parse_literal("null")?;
                Ok(Json::Null)
            }
            b't' => {
                self.parse_literal("true")?;
                Ok(Json::Bool(true))
            }
            b'f' => {
                self.parse_literal("false")?;
                Ok(Json::Bool(false))
            }
            b'"' => Ok(Json::String(self.parse_string()?)),
            b'[' => self.parse_array(),
            b'{' => self.parse_object(),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!(
                "unexpected byte 0x{other:02x} at byte {}",
                self.pos
            )),
        }
    }

    fn parse_literal(&mut self, literal: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(literal.as_bytes()) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(format!(
                "invalid literal at byte {} (expected {literal})",
                self.pos
            ))
        }
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(format!("number has a leading zero at byte {start}"));
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at byte {start}")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let digits_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == digits_start {
                return Err(format!("fraction has no digits at byte {}", self.pos - 1));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let digits_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == digits_start {
                return Err(format!("exponent has no digits at byte {}", self.pos - 1));
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| format!("invalid number bytes at byte {start}"))?;
        let number: f64 = text
            .parse()
            .map_err(|_| format!("invalid number {text:?} at byte {start}"))?;
        if !number.is_finite() {
            return Err(format!("number out of range at byte {start}"));
        }
        Ok(Json::Number(number))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected string at byte {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let start = self.pos;
            while self.pos < self.bytes.len() {
                let byte = self.bytes[self.pos];
                if byte == b'"' || byte == b'\\' {
                    break;
                }
                if byte < 0x20 {
                    return Err(format!(
                        "unescaped control character 0x{byte:02x} in string at byte {}",
                        self.pos
                    ));
                }
                self.pos += 1;
            }
            if self.pos > start {
                let chunk = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| format!("invalid UTF-8 in string at byte {start}"))?;
                out.push_str(chunk);
            }
            let byte = self
                .bytes
                .get(self.pos)
                .copied()
                .ok_or_else(|| "unterminated JSON string".to_string())?;
            if byte == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            self.pos += 1;
            let escape = self
                .bytes
                .get(self.pos)
                .copied()
                .ok_or_else(|| "unterminated escape sequence in JSON string".to_string())?;
            self.pos += 1;
            match escape {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let first = self.parse_hex4()?;
                    let codepoint = if (0xD800..=0xDBFF).contains(&first) {
                        if self.peek() != Some(b'\\')
                            || self.bytes.get(self.pos + 1).copied() != Some(b'u')
                        {
                            return Err(format!(
                                "high surrogate 0x{first:04X} is not followed by a low surrogate at byte {}",
                                self.pos
                            ));
                        }
                        self.pos += 2;
                        let second = self.parse_hex4()?;
                        if !(0xDC00..=0xDFFF).contains(&second) {
                            return Err(format!(
                                "invalid low surrogate 0x{second:04X} after high surrogate at byte {}",
                                self.pos
                            ));
                        }
                        0x10000 + (((first as u32) - 0xD800) << 10) + ((second as u32) - 0xDC00)
                    } else if (0xDC00..=0xDFFF).contains(&first) {
                        return Err(format!(
                            "unexpected low surrogate 0x{first:04X} at byte {}",
                            self.pos
                        ));
                    } else {
                        first as u32
                    };
                    let ch = char::from_u32(codepoint).ok_or_else(|| {
                        format!("invalid Unicode escape 0x{first:04X} at byte {}", self.pos)
                    })?;
                    out.push(ch);
                }
                other => {
                    return Err(format!(
                        "invalid escape sequence \\{} at byte {}",
                        other as char,
                        self.pos - 1
                    ));
                }
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape in JSON string".to_string());
        }
        let mut value: u16 = 0;
        for _ in 0..4 {
            let byte = self.bytes[self.pos];
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u16,
                b'a'..=b'f' => (byte - b'a' + 10) as u16,
                b'A'..=b'F' => (byte - b'A' + 10) as u16,
                _ => {
                    return Err(format!(
                        "invalid hex digit 0x{byte:02x} in \\u escape at byte {}",
                        self.pos
                    ));
                }
            };
            value = (value << 4) | digit;
            self.pos += 1;
        }
        Ok(value)
    }

    fn parse_array(&mut self) -> Result<Json, String> {
        self.pos += 1;
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(format!("JSON nesting exceeds {MAX_JSON_DEPTH} levels"));
        }
        let mut values = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Json::Array(values));
        }
        loop {
            values.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(format!("trailing comma in array at byte {}", self.pos));
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Json::Array(values));
                }
                Some(_) => {
                    return Err(format!("expected ',' or ']' in array at byte {}", self.pos));
                }
                None => return Err("unterminated JSON array".to_string()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Json, String> {
        self.pos += 1;
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(format!("JSON nesting exceeds {MAX_JSON_DEPTH} levels"));
        }
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Json::Object(map));
        }
        loop {
            if self.peek() != Some(b'"') {
                return Err(format!(
                    "expected string key in object at byte {}",
                    self.pos
                ));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!(
                    "expected ':' after object key at byte {}",
                    self.pos
                ));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            map.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        return Err(format!("trailing comma in object at byte {}", self.pos));
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Json::Object(map));
                }
                Some(_) => {
                    return Err(format!(
                        "expected ',' or '}}' in object at byte {}",
                        self.pos
                    ));
                }
                None => return Err("unterminated JSON object".to_string()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    fn hex(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    fn parse_json(text: &str) -> Json {
        Json::parse(text).unwrap_or_else(|err| panic!("JSON should parse: {err}; input={text:?}"))
    }

    fn server_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0f));
        let len = payload.len();
        if len <= 125 {
            out.push(len as u8);
        } else if len <= 0xffff {
            out.push(126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn h5_bridge_js_is_embedded_and_well_formed() {
        assert!(!H5_BRIDGE_JS.is_empty());
        assert!(H5_BRIDGE_JS.contains("window.__AOQI_RUST__"));
        assert!(H5_BRIDGE_JS.contains("sendXtMessage"));
        assert!(H5_BRIDGE_JS.contains("health"));
    }

    #[test]
    fn json_parse_roundtrip_nested_and_unicode() {
        let input = r#"{"id":7,"result":{"ok":true,"empty":null,"num":-12.5e2,"arr":[1,0,-0.25,"a\"b\\c\/d\n\t",false,null],"text":"中文 😀 \u4e2d\u6587 \ud83d\ude00"}}"#;
        let value = parse_json(input);
        assert_eq!(value.get("id").and_then(Json::as_f64), Some(7.0));
        let result = value.get("result").unwrap();
        assert_eq!(result.get("ok"), Some(&Json::Bool(true)));
        assert_eq!(result.get("empty"), Some(&Json::Null));
        assert_eq!(result.get("num").and_then(Json::as_f64), Some(-1250.0));
        let array = result.get("arr").and_then(Json::as_array).unwrap();
        assert_eq!(array.len(), 6);
        assert_eq!(array[0].as_f64(), Some(1.0));
        assert_eq!(array[1].as_f64(), Some(0.0));
        assert_eq!(array[2].as_f64(), Some(-0.25));
        assert_eq!(array[3].as_str(), Some("a\"b\\c/d\n\t"));
        assert_eq!(array[4], Json::Bool(false));
        assert_eq!(array[5], Json::Null);
        assert_eq!(
            result.get("text").and_then(Json::as_str),
            Some("中文 😀 中文 😀")
        );

        let serialized = value.to_json_string();
        assert_eq!(parse_json(&serialized), value);
        assert!(serialized.contains("😀"));
        assert!(!serialized.contains("\\ud83d"));
        assert!(serialized.starts_with("{\"id\":7,\"result\":{\"arr\":["));
    }

    #[test]
    fn json_escaping_roundtrips_and_matches_expected_text() {
        let original = "quote=\" slash=\\ newline=\n tab=\t cr=\r bs=\u{0008} ff=\u{000C} ctrl=\u{0001} 中文😀";
        let quoted = json_quote(original);
        assert!(quoted.starts_with("\"quote=\\\""));
        assert!(quoted.contains("slash=\\\\"));
        assert!(quoted.contains("newline=\\n"));
        assert!(quoted.contains("tab=\\t"));
        assert!(quoted.contains("cr=\\r"));
        assert!(quoted.contains("bs=\\b"));
        assert!(quoted.contains("ff=\\f"));
        assert!(quoted.contains("ctrl=\\u0001"));
        assert!(quoted.ends_with("中文😀\""));
        assert!(!quoted.contains('\n'));
        assert!(!quoted.contains('\r'));
        assert_eq!(parse_json(&quoted).as_str(), Some(original));
        assert_eq!(json_quote("a/b"), "\"a/b\"");
        assert_eq!(json_quote(""), "\"\"");

        let expression = "return \"x\" + '\\n' + `😀`;\n// end\u{0001}";
        let params = parse_json(&runtime_evaluate_params(expression));
        assert_eq!(
            params.get("expression").and_then(Json::as_str),
            Some(expression)
        );
        assert_eq!(params.get("awaitPromise"), Some(&Json::Bool(true)));
        assert_eq!(params.get("returnByValue"), Some(&Json::Bool(true)));
    }

    #[test]
    fn json_rejects_malformed_input_and_excessive_depth() {
        let bad_inputs = [
            "",
            "   ",
            "{",
            "[1,]",
            "{\"a\":1,}",
            "\"abc",
            "\"\\x\"",
            "\"line\nbreak\"",
            "01",
            "-",
            "1.",
            "1e",
            "tru",
            "null x",
            "{\"a\" 1}",
            "[1 2]",
            "{\"a\":1 \"b\":2}",
            "\"\\uD800\"",
            "\"\\uDC00\"",
            "\"\\uD800\\u0041\"",
            "\"\\u12\"",
            "NaN",
            "Infinity",
            "1e999",
        ];
        for bad in bad_inputs {
            assert!(Json::parse(bad).is_err(), "should reject {bad:?}");
        }
        let too_deep = format!(
            "{}1{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        let err = Json::parse(&too_deep).unwrap_err();
        assert!(err.contains("nesting"), "unexpected error: {err}");
        let at_limit = format!(
            "{}1{}",
            "[".repeat(MAX_JSON_DEPTH),
            "]".repeat(MAX_JSON_DEPTH)
        );
        assert!(Json::parse(&at_limit).is_ok());
    }

    #[test]
    fn base64_known_vectors_and_random_ws_keys() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xff, 0xff, 0xff]), "////");
        assert_eq!(base64_encode(&[0x00, 0x10, 0x83]), "ABCD");

        let first = generate_ws_key();
        let second = generate_ws_key();
        assert_eq!(first.len(), 24);
        assert!(first.ends_with("=="));
        assert_eq!(second.len(), 24);
        assert_ne!(first, second);
    }

    #[test]
    fn sha1_and_websocket_accept_match_rfc_vectors() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(&sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn handshake_parser_checks_101_and_accept_when_present() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let good = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
        assert!(parse_ws_handshake(good, key).is_ok());

        let wrong_accept = good.replace(
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        );
        let err = parse_ws_handshake(&wrong_accept, key).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("Sec-WebSocket-Accept mismatch"));

        let bad_status = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        let err = parse_ws_handshake(bad_status, key).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("expected HTTP 101"));

        let no_accept = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";
        assert!(parse_ws_handshake(no_accept, key).is_ok());
    }

    #[test]
    fn masked_client_frame_headers_at_length_boundaries() {
        let mask = [0x37, 0xfa, 0x21, 0x3d];
        for len in [0usize, 1, 125, 126, 127, 65535, 65536, 70000] {
            let payload: Vec<u8> = (0..len).map(|index| (index % 251) as u8).collect();
            let frame = encode_frame_with_mask(OP_TEXT, &payload, mask);
            assert_eq!(frame[0], 0x81, "FIN + text opcode for len {len}");
            assert_eq!(frame[1] & 0x80, 0x80, "client frame must be masked");
            let header_len = if len <= 125 {
                assert_eq!(frame[1], 0x80 | len as u8);
                2
            } else if len <= 0xffff {
                assert_eq!(frame[1], 0x80 | 126);
                assert_eq!(&frame[2..4], &(len as u16).to_be_bytes());
                4
            } else {
                assert_eq!(frame[1], 0x80 | 127);
                assert_eq!(&frame[2..10], &(len as u64).to_be_bytes());
                10
            };
            assert_eq!(frame.len(), header_len + 4 + len);
            assert_eq!(&frame[header_len..header_len + 4], &mask);
            let unmasked: Vec<u8> = frame[header_len + 4..]
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ mask[index & 3])
                .collect();
            assert_eq!(unmasked, payload);
        }

        let random_masked = encode_client_frame(OP_TEXT, b"hi");
        assert_eq!(random_masked[0], 0x81);
        assert_eq!(random_masked[1], 0x82);
        assert_eq!(random_masked.len(), 2 + 4 + 2);
        let zero_mask = encode_frame_with_mask(OP_PING, b"abc", [0, 0, 0, 0]);
        assert_eq!(&zero_mask[2..6], &[0, 0, 0, 0]);
        assert_eq!(&zero_mask[6..], b"abc");
    }

    #[test]
    fn read_frame_parses_7_16_64_bit_lengths_and_masks() {
        for len in [0usize, 1, 125, 126, 65535, 65536, 70000] {
            let payload: Vec<u8> = (0..len).map(|index| (index % 239) as u8).collect();
            let wire = server_frame(true, OP_TEXT, &payload);
            let mut cursor = Cursor::new(wire);
            let frame = read_frame(&mut cursor).unwrap();
            assert!(frame.fin);
            assert_eq!(frame.opcode, OP_TEXT);
            assert_eq!(frame.payload, payload, "payload mismatch for len {len}");
            assert_eq!(cursor.position() as usize, cursor.get_ref().len());
        }

        let masked = encode_frame_with_mask(OP_BINARY, b"masked payload", [1, 2, 3, 4]);
        let mut cursor = Cursor::new(masked);
        let frame = read_frame(&mut cursor).unwrap();
        assert_eq!(frame.opcode, OP_BINARY);
        assert_eq!(frame.payload, b"masked payload");

        let non_final_ping = server_frame(false, OP_PING, b"");
        let err = read_frame(&mut Cursor::new(non_final_ping)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let oversized_ping = server_frame(true, OP_PING, &vec![0u8; 126]);
        assert!(read_frame(&mut Cursor::new(oversized_ping)).is_err());
        assert!(read_frame(&mut Cursor::new(vec![0x83, 0x00])).is_err());
        assert!(read_frame(&mut Cursor::new(vec![0xC1, 0x00])).is_err());
        assert!(read_frame(&mut Cursor::new(vec![
            0x81, 0x7E, 0x00, 0x05, 1, 2, 3, 4, 5
        ]))
        .is_err());
        assert!(read_frame(&mut Cursor::new(vec![0x81])).is_err());

        let mut too_large_header = vec![0x81, 0xFF];
        too_large_header.extend_from_slice(&((MAX_MESSAGE_SIZE as u64) + 1).to_be_bytes());
        let err = read_frame(&mut Cursor::new(too_large_header)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("exceeds"));
    }

    #[test]
    fn http_response_parser_handles_length_chunked_and_errors() {
        let body = r#"[{"id":"x"}]"#;
        let fixed = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}ignored trailing bytes",
            body.len(),
            body
        );
        assert_eq!(
            parse_http_response(fixed.as_bytes()).unwrap(),
            body.as_bytes()
        );

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5;ext=1\r\npedia\r\n0\r\n\r\n";
        assert_eq!(parse_http_response(chunked).unwrap(), b"Wikipedia");

        let close_delimited = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n[]";
        assert_eq!(parse_http_response(close_delimited).unwrap(), b"[]");

        let not_found = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
        let err = parse_http_response(not_found).unwrap_err();
        assert!(err.to_string().contains("404"));

        let truncated = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort";
        let err = parse_http_response(truncated).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);

        let bad_chunk =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nZ\r\nabc\r\n0\r\n\r\n";
        let err = parse_http_response(bad_chunk).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("invalid chunk size"));

        assert!(parse_http_response(b"HTTP/1.1 200 OK\r\n").is_err());

        let complete = b"HTTP/1.1 200 OK\r\nContent-Length:5\r\n\r\nhello";
        assert!(http_response_is_complete(complete).unwrap());
        assert!(
            !http_response_is_complete(b"HTTP/1.1 200 OK\r\nContent-Length:5\r\n\r\nhel").unwrap()
        );
        assert!(!http_response_is_complete(b"HTTP/1.1 200 OK\r\n").unwrap());
        assert!(!http_response_is_complete(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npe"
        )
        .unwrap());
        assert!(!http_response_is_complete(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n0\r\n"
        )
        .unwrap());
        assert!(http_response_is_complete(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n0\r\n\r\n"
        )
        .unwrap());
        assert!(http_response_is_complete(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Trailer: 1\r\n\r\n"
        )
        .unwrap());
    }

    #[test]
    fn target_json_parser_filters_pages_and_selects_preferred_or_first() {
        let body = r#"[
          {"id":"sw","type":"service_worker","title":"sw","url":"https://aoqi.100bt.com/h5/sw.js","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/sw"},
          {"id":"other","type":"page","title":"Other","url":"https://example.com/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/other"},
          {"id":"h5","type":"page","title":"Aoqi H5","url":"https://aoqi.100bt.com/h5/?from=devtools","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/h5"},
          {"id":"h5-2","type":"page","title":"Aoqi H5 2","url":"https://aoqi.100bt.com/h5/2","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/h5-2"},
          {"id":"nows","type":"page","title":"No WS","url":"https://aoqi.100bt.com/h5/none"},
          "not-an-object"
        ]"#;
        let targets = parse_targets(body).unwrap();
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0].id, "other");
        assert_eq!(targets[1].id, "h5");
        assert_eq!(targets[2].id, "h5-2");
        let chosen = choose_page_target(targets, 9222).unwrap();
        assert_eq!(
            chosen,
            TargetInfo {
                id: "h5".to_string(),
                title: "Aoqi H5".to_string(),
                url: "https://aoqi.100bt.com/h5/?from=devtools".to_string(),
                ws_url: "ws://127.0.0.1:9222/devtools/page/h5".to_string(),
            }
        );

        let no_preferred = r#"[
          {"id":"one","type":"page","title":"One","url":"https://example.com/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/one"},
          {"id":"two","type":"page","title":"Two","url":"https://example.org/two","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/two"}
        ]"#;
        let fallback = choose_page_target(parse_targets(no_preferred).unwrap(), 9222).unwrap();
        assert_eq!(fallback.id, "one");

        let no_pages = parse_targets(
            r#"[{"id":"w","type":"worker","url":"https://example.com/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/w"}]"#,
        )
        .unwrap();
        let err = choose_page_target(no_pages, 9222).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        assert!(parse_targets("{}").is_err());
        assert!(parse_targets("not json").is_err());
    }

    #[test]
    fn evaluate_result_extraction_and_json_projection() {
        let result = parse_json(r#"{"result":{"type":"string","value":"hello \"world\"\n"}}"#);
        let value = eval_value_from_result(&result).unwrap();
        assert_eq!(value, EvalValue::String("hello \"world\"\n".to_string()));
        assert_eq!(value.as_str(), Some("hello \"world\"\n"));
        assert_eq!(
            eval_value_to_json_text(&value).unwrap(),
            "hello \"world\"\n"
        );
        assert!(!value.is_nullish());

        let result =
            parse_json(r#"{"result":{"type":"object","value":{"b":2,"a":[1,true,null,"x"]}}}"#);
        let value = eval_value_from_result(&result).unwrap();
        assert_eq!(
            value,
            EvalValue::Json(r#"{"a":[1,true,null,"x"],"b":2}"#.to_string())
        );
        assert_eq!(
            eval_value_to_json_text(&value).unwrap(),
            r#"{"a":[1,true,null,"x"],"b":2}"#
        );

        let result =
            parse_json(r#"{"result":{"type":"object","subtype":"array","value":[1,2,3]}}"#);
        let value = eval_value_from_result(&result).unwrap();
        assert_eq!(value, EvalValue::Json("[1,2,3]".to_string()));
        assert_eq!(eval_value_to_json_text(&value).unwrap(), "[1,2,3]");

        for (result_text, expected, json_text) in [
            (
                r#"{"result":{"type":"number","value":42.5}}"#,
                EvalValue::Number(42.5),
                "42.5",
            ),
            (
                r#"{"result":{"type":"number","value":2}}"#,
                EvalValue::Number(2.0),
                "2",
            ),
            (
                r#"{"result":{"type":"boolean","value":true}}"#,
                EvalValue::Bool(true),
                "true",
            ),
            (
                r#"{"result":{"type":"boolean","value":false}}"#,
                EvalValue::Bool(false),
                "false",
            ),
            (
                r#"{"result":{"type":"object","subtype":"null","value":null}}"#,
                EvalValue::Null,
                "null",
            ),
            (
                r#"{"result":{"type":"undefined"}}"#,
                EvalValue::Undefined,
                "null",
            ),
        ] {
            let value = eval_value_from_result(&parse_json(result_text)).unwrap();
            assert_eq!(value, expected);
            assert_eq!(eval_value_to_json_text(&value).unwrap(), json_text);
        }
        assert!(EvalValue::Null.is_nullish());
        assert!(EvalValue::Undefined.is_nullish());
        assert_eq!(EvalValue::Bool(true).as_bool(), Some(true));
        assert_eq!(EvalValue::Number(1.5).as_f64(), Some(1.5));
        assert_eq!(EvalValue::String("x".to_string()).as_str(), Some("x"));
        assert_eq!(EvalValue::Bool(true).as_str(), None);

        let unserializable = parse_json(
            r#"{"result":{"type":"number","unserializableValue":"NaN","description":"NaN"}}"#,
        );
        let value = eval_value_from_result(&unserializable).unwrap();
        assert_eq!(
            value,
            EvalValue::Unserializable {
                type_name: "number".to_string(),
                description: Some("NaN".to_string()),
            }
        );
        let err = eval_value_to_json_text(&value).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("non-JSON number value: NaN"));

        let function = parse_json(
            r#"{"result":{"type":"function","className":"Function","description":"function f(){}"}}"#,
        );
        let value = eval_value_from_result(&function).unwrap();
        assert_eq!(
            value,
            EvalValue::Unserializable {
                type_name: "function".to_string(),
                description: Some("function f(){}".to_string()),
            }
        );

        let exception = parse_json(
            r#"{"result":{"type":"object","subtype":"error","description":"TypeError: boom"},"exceptionDetails":{"exceptionId":1,"text":"Uncaught","lineNumber":3,"columnNumber":7,"exception":{"type":"object","subtype":"error","description":"TypeError: boom\n    at <anonymous>:1:8"}}}"#,
        );
        let err = eval_value_from_result(&exception).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        let message = err.to_string();
        assert!(
            message.contains("JavaScript exception: Uncaught"),
            "{message}"
        );
        assert!(message.contains("TypeError: boom"), "{message}");
        assert!(
            message.contains("lineNumber 3, columnNumber 7"),
            "{message}"
        );

        let missing = parse_json("{}");
        let err = eval_value_from_result(&missing).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn cdp_error_and_params_validation() {
        let error = parse_json(
            r#"{"code":-32000,"message":"Cannot find context with specified id","data":{"detail":"ctx-7"}}"#,
        );
        let err = format_cdp_error("Runtime.evaluate", &error);
        assert_eq!(err.kind(), io::ErrorKind::Other);
        let message = err.to_string();
        assert!(
            message.contains("CDP error for Runtime.evaluate"),
            "{message}"
        );
        assert!(message.contains("[-32000]"), "{message}");
        assert!(
            message.contains("Cannot find context with specified id"),
            "{message}"
        );
        assert!(message.contains("{\"detail\":\"ctx-7\"}"), "{message}");

        assert_eq!(validate_params(" {\"a\":1} ").unwrap(), "{\"a\":1}");
        assert_eq!(validate_params("{}").unwrap(), "{}");
        for bad in ["", "   ", "[]", "null", "{bad}", "{\"a\":}"] {
            let err = validate_params(bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "input={bad:?}");
        }
    }

    #[test]
    fn ws_url_parser_enforces_loopback_and_safe_paths() {
        let parsed = WsUrl::parse("ws://127.0.0.1:9222/devtools/page/ABC?x=1").unwrap();
        assert_eq!(parsed.host, "127.0.0.1");
        assert_eq!(parsed.port, 9222);
        assert_eq!(parsed.path, "/devtools/page/ABC?x=1");
        assert_eq!(parsed.host_header, "127.0.0.1:9222");
        assert_eq!(
            parsed.socket_addr().unwrap(),
            SocketAddr::from(([127, 0, 0, 1], 9222))
        );

        let local = WsUrl::parse("ws://localhost:9333/devtools/browser/x").unwrap();
        assert_eq!(local.host, "localhost");
        assert_eq!(
            local.socket_addr().unwrap(),
            SocketAddr::from(([127, 0, 0, 1], 9333))
        );
        assert_eq!(local.path, "/devtools/browser/x");

        let v6 = WsUrl::parse("ws://[::1]:9222/devtools/page/x").unwrap();
        assert_eq!(v6.host, "[::1]");
        assert_eq!(v6.host_header, "[::1]:9222");
        assert_eq!(
            v6.socket_addr().unwrap(),
            "[::1]:9222".parse::<SocketAddr>().unwrap()
        );

        for bad in [
            "wss://127.0.0.1:9222/devtools/page/x",
            "http://127.0.0.1:9222/devtools/page/x",
            "ws://example.com:9222/devtools/page/x",
            "ws://127.0.0.1:0/devtools/page/x",
            "ws://127.0.0.1:99999/devtools/page/x",
            "ws://127.0.0.1:abc/devtools/page/x",
            "ws://127.0.0.1:9222/bad path",
            "ws://127.0.0.1:9222/a\r\nInjected: 1",
            "ws://127.0.0.1:9222/#frag",
            "ws://:9222/devtools/page/x",
        ] {
            let err = WsUrl::parse(bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "URL={bad:?}");
        }
    }

    fn read_http_request_head(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut one = [0u8; 1];
        loop {
            match stream.read(&mut one) {
                Ok(1) => {
                    bytes.push(one[0]);
                    if bytes.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                Ok(_) => panic!(
                    "unexpected EOF while reading HTTP request: {:?}",
                    String::from_utf8_lossy(&bytes)
                ),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => panic!("failed to read HTTP request: {err}"),
            }
        }
        String::from_utf8(bytes).expect("HTTP request head is UTF-8")
    }

    fn header_value(head: &str, name: &str) -> Option<String> {
        head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            if key.trim().eq_ignore_ascii_case(name) {
                Some(value.trim().to_string())
            } else {
                None
            }
        })
    }

    fn write_upgrade_101(stream: &mut TcpStream, request_head: &str) {
        let key = header_value(request_head, "Sec-WebSocket-Key")
            .expect("Sec-WebSocket-Key header is missing from client handshake");
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            websocket_accept(&key)
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
    }

    fn send_server_frame(stream: &mut TcpStream, fin: bool, opcode: u8, payload: &[u8]) {
        stream
            .write_all(&server_frame(fin, opcode, payload))
            .unwrap();
        stream.flush().unwrap();
    }

    fn read_client_frame(stream: &mut TcpStream) -> Frame {
        read_frame(stream).expect("read client WebSocket frame")
    }

    #[test]
    fn websocket_roundtrip_with_fake_cdp_server() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let expression = format!(
            "document.title + \"\\n\\\"😀\\\"\" + \"{}\"",
            "x".repeat(300)
        );
        let long_answer = format!("标题-{}-end", "答".repeat(160));
        let expression_for_server = expression.clone();
        let long_answer_for_server = long_answer.clone();

        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let head = read_http_request_head(&mut stream);
            assert_eq!(head.lines().next(), Some("GET /devtools/page/ABC HTTP/1.1"));
            let expected_host = format!("127.0.0.1:{port}");
            assert_eq!(
                header_value(&head, "Host").as_deref(),
                Some(expected_host.as_str())
            );
            assert_eq!(header_value(&head, "Upgrade").as_deref(), Some("websocket"));
            assert_eq!(
                header_value(&head, "Connection").as_deref(),
                Some("Upgrade")
            );
            assert_eq!(
                header_value(&head, "Sec-WebSocket-Version").as_deref(),
                Some("13")
            );
            let key = header_value(&head, "Sec-WebSocket-Key").unwrap();
            assert_eq!(key.len(), 24);
            assert!(key.ends_with("=="));
            write_upgrade_101(&mut stream, &head);

            let request_frame = read_client_frame(&mut stream);
            assert!(request_frame.fin);
            assert_eq!(request_frame.opcode, OP_TEXT);
            let request = parse_json(&String::from_utf8(request_frame.payload).unwrap());
            assert_eq!(request.get("id").and_then(Json::as_f64), Some(1.0));
            assert_eq!(
                request.get("method").and_then(Json::as_str),
                Some("Runtime.evaluate")
            );
            let params = request.get("params").unwrap();
            assert_eq!(
                params.get("expression").and_then(Json::as_str),
                Some(expression_for_server.as_str())
            );
            assert_eq!(params.get("awaitPromise"), Some(&Json::Bool(true)));
            assert_eq!(params.get("returnByValue"), Some(&Json::Bool(true)));

            send_server_frame(
                &mut stream,
                true,
                OP_TEXT,
                br#"{"method":"Page.loadEventFired","params":{"timestamp":1.5}}"#,
            );
            send_server_frame(&mut stream, true, OP_PING, b"hb");
            let pong = read_client_frame(&mut stream);
            assert_eq!(pong.opcode, OP_PONG);
            assert!(pong.fin);
            assert_eq!(pong.payload, b"hb");

            let mut response =
                String::from("{\"id\":1,\"result\":{\"result\":{\"type\":\"string\",\"value\":");
            response.push_str(&json_quote(&long_answer_for_server));
            response.push_str("}}}");
            let response_bytes = response.as_bytes();
            assert!(response_bytes.len() > 200);
            let first = 17;
            let second = 47;
            send_server_frame(&mut stream, false, OP_TEXT, &response_bytes[..first]);
            send_server_frame(&mut stream, true, OP_PING, b"mid");
            let mid_pong = read_client_frame(&mut stream);
            assert_eq!(mid_pong.opcode, OP_PONG);
            assert_eq!(mid_pong.payload, b"mid");
            send_server_frame(
                &mut stream,
                false,
                OP_CONTINUATION,
                &response_bytes[first..first + second],
            );
            send_server_frame(
                &mut stream,
                true,
                OP_CONTINUATION,
                &response_bytes[first + second..],
            );

            let request_frame = read_client_frame(&mut stream);
            assert_eq!(request_frame.opcode, OP_TEXT);
            let request = parse_json(&String::from_utf8(request_frame.payload).unwrap());
            assert_eq!(request.get("id").and_then(Json::as_f64), Some(2.0));
            assert_eq!(
                request.get("method").and_then(Json::as_str),
                Some("Runtime.evaluate")
            );
            assert_eq!(
                request
                    .get("params")
                    .and_then(|params| params.get("expression"))
                    .and_then(Json::as_str),
                Some("1+1")
            );
            send_server_frame(&mut stream, true, OP_BINARY, b"ignored binary event");
            send_server_frame(
                &mut stream,
                true,
                OP_TEXT,
                br#"{"id":2,"result":{"result":{"type":"number","value":2}}}"#,
            );

            let request_frame = read_client_frame(&mut stream);
            assert_eq!(request_frame.opcode, OP_TEXT);
            let request = parse_json(&String::from_utf8(request_frame.payload).unwrap());
            assert_eq!(request.get("id").and_then(Json::as_f64), Some(3.0));
            assert_eq!(
                request.get("method").and_then(Json::as_str),
                Some("Page.getFrameTree")
            );
            send_server_frame(
                &mut stream,
                true,
                OP_TEXT,
                br#"{"id":3,"result":{"frameTree":{"frame":{"id":"F","url":"about:blank"}}}}"#,
            );

            let close_frame = read_client_frame(&mut stream);
            assert_eq!(close_frame.opcode, OP_CLOSE);
            assert_eq!(close_frame.payload, 1000u16.to_be_bytes());
            send_server_frame(&mut stream, true, OP_CLOSE, &close_frame.payload);
        });

        let url = format!("ws://127.0.0.1:{port}/devtools/page/ABC");
        let mut client = CdpClient::connect_ws_url(&url).expect("connect and handshake");
        let answer = client.evaluate_json(&expression).expect("evaluate_json");
        assert_eq!(answer, long_answer);
        let value = client.evaluate("1+1").expect("evaluate");
        assert_eq!(value, EvalValue::Number(2.0));
        assert_eq!(value.as_f64(), Some(2.0));
        let raw = client.call("Page.getFrameTree", "{}").expect("call raw");
        assert_eq!(
            raw,
            r#"{"id":3,"result":{"frameTree":{"frame":{"id":"F","url":"about:blank"}}}}"#
        );
        client.close().expect("send close");
        handle.join().expect("fake CDP server thread panicked");
    }

    #[test]
    fn call_and_call_result_surface_cdp_errors() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let head = read_http_request_head(&mut stream);
            assert_eq!(
                head.lines().next(),
                Some("GET /devtools/browser/ROOT HTTP/1.1")
            );
            write_upgrade_101(&mut stream, &head);

            let request_frame = read_client_frame(&mut stream);
            assert_eq!(request_frame.opcode, OP_TEXT);
            let request = parse_json(&String::from_utf8(request_frame.payload).unwrap());
            assert_eq!(request.get("id").and_then(Json::as_f64), Some(1.0));
            assert_eq!(
                request.get("method").and_then(Json::as_str),
                Some("Runtime.evaluate")
            );
            assert_eq!(
                request
                    .get("params")
                    .and_then(Json::as_object)
                    .map(BTreeMap::is_empty),
                Some(true)
            );
            send_server_frame(
                &mut stream,
                true,
                OP_TEXT,
                br#"{"id":1,"error":{"code":-32000,"message":"Cannot find context with specified id","data":"ctx-7"}}"#,
            );

            let request_frame = read_client_frame(&mut stream);
            assert_eq!(request_frame.opcode, OP_TEXT);
            let request = parse_json(&String::from_utf8(request_frame.payload).unwrap());
            assert_eq!(request.get("id").and_then(Json::as_f64), Some(2.0));
            assert_eq!(
                request.get("method").and_then(Json::as_str),
                Some("Page.navigate")
            );
            assert_eq!(
                request
                    .get("params")
                    .and_then(|params| params.get("url"))
                    .and_then(Json::as_str),
                Some("https://aoqi.100bt.com/h5/")
            );
            send_server_frame(
                &mut stream,
                true,
                OP_TEXT,
                br#"{"id":2,"error":{"code":-32601,"message":"'Page.navigate' wasn't found"}}"#,
            );
        });

        let url = format!("ws://127.0.0.1:{port}/devtools/browser/ROOT");
        let mut client = CdpClient::connect_ws_url(&url).expect("connect and handshake");
        let err = client.call("Runtime.evaluate", "{}").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        let message = err.to_string();
        assert!(
            message.contains("CDP error for Runtime.evaluate"),
            "{message}"
        );
        assert!(message.contains("[-32000]"), "{message}");
        assert!(
            message.contains("Cannot find context with specified id"),
            "{message}"
        );
        assert!(message.contains("ctx-7"), "{message}");

        let params = r#"{"url":"https://aoqi.100bt.com/h5/"}"#;
        let err = client.call_result("Page.navigate", params).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        let message = err.to_string();
        assert!(message.contains("CDP error for Page.navigate"), "{message}");
        assert!(message.contains("[-32601]"), "{message}");
        assert!(message.contains("wasn't found"), "{message}");
        handle.join().expect("fake CDP server thread panicked");
    }

    #[test]
    fn read_timeout_returns_timed_out_error_and_poisons_client() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let head = read_http_request_head(&mut stream);
            write_upgrade_101(&mut stream, &head);
            thread::sleep(Duration::from_millis(500));
        });

        let url = format!("ws://127.0.0.1:{port}/devtools/page/SILENT");
        let mut client = CdpClient::connect_ws_url(&url).expect("connect and handshake");
        client
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        let started = Instant::now();
        let err = client.call("Browser.getVersion", "{}").unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(
            err.kind(),
            io::ErrorKind::TimedOut,
            "unexpected timeout error: {err}"
        );
        assert!(
            elapsed >= Duration::from_millis(60),
            "returned too fast: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "returned too slowly: {elapsed:?}"
        );
        let second = client.call("Browser.getVersion", "{}").unwrap_err();
        assert_eq!(second.kind(), io::ErrorKind::NotConnected);
        assert!(client.close().is_ok());
        handle.join().expect("fake CDP server thread panicked");
    }

    #[test]
    fn find_page_target_and_ws_over_chunked_http() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = r#"[{"id":"other","type":"page","title":"Other","url":"https://example.com/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/other"},{"id":"h5","type":"page","title":"Aoqi H5","url":"https://aoqi.100bt.com/h5/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/h5"}]"#;
        let handle = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept HTTP client");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let head = read_http_request_head(&mut stream);
                assert_eq!(head.lines().next(), Some("GET /json/list HTTP/1.1"));
                let expected_host = format!("127.0.0.1:{port}");
                assert_eq!(
                    header_value(&head, "Host").as_deref(),
                    Some(expected_host.as_str())
                );
                assert_eq!(header_value(&head, "Connection").as_deref(), Some("close"));
                let bytes = body.as_bytes();
                let mut response = String::from(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=UTF-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                );
                for piece in [&bytes[..13], &bytes[13..29], &bytes[29..]] {
                    response.push_str(&format!("{:x}\r\n", piece.len()));
                    response.push_str(std::str::from_utf8(piece).unwrap());
                    response.push_str("\r\n");
                }
                response.push_str("0\r\n\r\n");
                stream.write_all(response.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let target = find_page_target(port).expect("find_page_target");
        assert_eq!(
            target,
            TargetInfo {
                id: "h5".to_string(),
                title: "Aoqi H5".to_string(),
                url: "https://aoqi.100bt.com/h5/".to_string(),
                ws_url: "ws://127.0.0.1:9222/devtools/page/h5".to_string(),
            }
        );
        let ws_url = find_page_ws(port).expect("find_page_ws");
        assert_eq!(ws_url, target.ws_url);
        handle.join().expect("fake HTTP server thread panicked");
    }

    #[test]
    fn find_page_target_does_not_wait_for_eof_when_server_keeps_socket_open() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept HTTP client");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let head = read_http_request_head(&mut stream);
            assert_eq!(head.lines().next(), Some("GET /json/list HTTP/1.1"));
            let body = r#"[{"id":"other","type":"page","title":"Other","url":"https://example.com/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/other"},{"id":"h5","type":"page","title":"Aoqi H5","url":"https://aoqi.100bt.com/h5/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/h5"}]"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length:{}\r\nContent-Type:application/json; charset=UTF-8\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        });

        let started = Instant::now();
        let target = find_page_target(port).expect("find_page_target over kept-alive socket");
        let elapsed = started.elapsed();
        assert_eq!(target.id, "h5");
        assert_eq!(target.ws_url, "ws://127.0.0.1:9222/devtools/page/h5");
        assert!(
            elapsed < Duration::from_secs(1),
            "find_page_target waited for EOF instead of Content-Length: {elapsed:?}"
        );
        let _ = release_tx.send(());
        handle.join().expect("fake HTTP server thread panicked");
    }
}
