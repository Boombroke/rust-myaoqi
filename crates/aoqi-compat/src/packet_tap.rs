//! Thread-safe SmartFoxServer / Aoqi TCP stream framer and packet tap.
//!
//! Accumulates arbitrary partial TCP byte chunks for both `Outbound` and `Inbound`
//! directions (bounded at 4 MiB per direction to prevent OOM on corrupt streams),
//! splits NUL-delimited (`\0`) and newline-delimited frames, decodes `%xt%` and
//! JSON extension packets via [`aoqi_protocol::parse_xt_frame`], keeps the last
//! 200 packets in a ring buffer for UI Diagnostics, and delivers decoded packets
//! to registered callbacks or channels.

use std::collections::VecDeque;
use std::fmt;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use aoqi_protocol::{infer_extension_from_cmd, parse_xt_frame, PacketDirection, XtPacket};
use aoqi_telemetry::{redact_sensitive, unix_millis};

use crate::amf3::decode_aoqi_binary_frame;

/// Maximum buffered byte length per stream direction before an incomplete frame
/// is dropped as corrupted (4 MiB).
pub const MAX_STREAM_BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of decoded `XtPacket`s retained in the diagnostics ring buffer.
pub const RECENT_PACKET_CAP: usize = 200;

/// Callback invoked whenever a new [`XtPacket`] is decoded from the socket stream.
pub type PacketCallback = Arc<dyn Fn(&XtPacket) + Send + Sync + 'static>;

/// Cumulative byte, frame, and decode statistics for a [`PacketTap`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PacketTapStats {
    pub inbound_bytes: u64,
    pub outbound_bytes: u64,
    pub inbound_frames: u64,
    pub outbound_frames: u64,
    pub decoded_packets: u64,
    pub ignored_frames: u64,
    pub buffer_overflows: u64,
}

struct PacketTapState {
    inbound_buf: Vec<u8>,
    outbound_buf: Vec<u8>,
    inbound_binary_mode: bool,
    outbound_binary_mode: bool,
    recent: VecDeque<XtPacket>,
    stats: PacketTapStats,
    listeners: Vec<PacketCallback>,
}

/// Thread-safe, cloneable tap for decoding SmartFoxServer/Aoqi TCP byte streams.
#[derive(Clone)]
pub struct PacketTap {
    inner: Arc<Mutex<PacketTapState>>,
}

impl fmt::Debug for PacketTap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stats = self.stats();
        f.debug_struct("PacketTap").field("stats", &stats).finish()
    }
}

impl Default for PacketTap {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketTap {
    /// Creates an empty `PacketTap` with no external listeners.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(PacketTapState {
                inbound_buf: Vec::new(),
                outbound_buf: Vec::new(),
                inbound_binary_mode: false,
                outbound_binary_mode: false,
                recent: VecDeque::with_capacity(RECENT_PACKET_CAP),
                stats: PacketTapStats::default(),
                listeners: Vec::new(),
            })),
        }
    }

    /// Creates a `PacketTap` wired to a packet callback.
    pub fn with_callback(callback: impl Fn(&XtPacket) + Send + Sync + 'static) -> Self {
        let tap = Self::new();
        tap.add_listener(callback);
        tap
    }

    /// Creates a `PacketTap` that forwards every decoded packet to `sender`.
    pub fn with_channel(sender: Sender<XtPacket>) -> Self {
        let tap = Self::new();
        tap.add_channel_listener(sender);
        tap
    }

    /// Registers an additional packet callback listener.
    pub fn add_listener(&self, callback: impl Fn(&XtPacket) + Send + Sync + 'static) {
        self.lock_state().listeners.push(Arc::new(callback));
    }

    /// Registers a channel sender to receive clones of every decoded packet.
    pub fn add_channel_listener(&self, sender: Sender<XtPacket>) {
        let tx = Mutex::new(sender);
        self.add_listener(move |pkt| {
            if let Ok(guard) = tx.lock() {
                let _ = guard.send(pkt.clone());
            }
        });
    }

    /// Convenience helper that creates and attaches a new `mpsc::Receiver<XtPacket>`.
    pub fn subscribe_channel(&self) -> Receiver<XtPacket> {
        let (tx, rx) = mpsc::channel();
        self.add_channel_listener(tx);
        rx
    }

    /// Feeds raw TCP bytes for the given `direction` and returns all newly decoded packets.
    ///
    /// Decoded packets are also appended to the 200-entry diagnostics ring buffer
    /// and delivered to all registered listeners after releasing the internal lock.
    pub fn feed(&self, direction: PacketDirection, bytes: &[u8]) -> Vec<XtPacket> {
        if bytes.is_empty() {
            return Vec::new();
        }
        let now_ms = unix_millis();
        let (decoded, listeners) = {
            let mut state = self.lock_state();
            match direction {
                PacketDirection::Inbound => {
                    state.stats.inbound_bytes = state
                        .stats
                        .inbound_bytes
                        .saturating_add(bytes.len() as u64);
                }
                PacketDirection::Outbound => {
                    state.stats.outbound_bytes = state
                        .stats
                        .outbound_bytes
                        .saturating_add(bytes.len() as u64);
                }
            }

            let decoded = state.ingest_bytes(direction, bytes, now_ms);
            for pkt in &decoded {
                if state.recent.len() >= RECENT_PACKET_CAP {
                    state.recent.pop_front();
                }
                state.recent.push_back(pkt.clone());
            }

            let listeners = if decoded.is_empty() {
                Vec::new()
            } else {
                state.listeners.clone()
            };
            (decoded, listeners)
        };

        for pkt in &decoded {
            for listener in &listeners {
                listener(pkt);
            }
        }

        decoded
    }

    /// Feeds raw server -> client TCP bytes.
    pub fn feed_inbound(&self, bytes: &[u8]) -> Vec<XtPacket> {
        self.feed(PacketDirection::Inbound, bytes)
    }

    /// Feeds raw client -> server TCP bytes.
    pub fn feed_outbound(&self, bytes: &[u8]) -> Vec<XtPacket> {
        self.feed(PacketDirection::Outbound, bytes)
    }

    /// Directly records an already-decoded plaintext [`XtPacket`] (such as an
    /// outbound `SocketClient.sendXtMessage` call intercepted inside AVM2 before
    /// FlasCC rolling-XOR encryption) into history and delivers it to all listeners.
    pub fn record_plaintext_packet(&self, pkt: XtPacket) {
        let listeners = {
            let mut state = self.lock_state();
            state.stats.decoded_packets = state.stats.decoded_packets.saturating_add(1);
            match pkt.direction {
                PacketDirection::Inbound => {
                    state.stats.inbound_frames = state.stats.inbound_frames.saturating_add(1);
                }
                PacketDirection::Outbound => {
                    state.stats.outbound_frames = state.stats.outbound_frames.saturating_add(1);
                }
            }
            if state.recent.len() >= RECENT_PACKET_CAP {
                state.recent.pop_front();
            }
            state.recent.push_back(pkt.clone());
            state.listeners.clone()
        };
        for listener in &listeners {
            listener(&pkt);
        }
    }

    /// Returns up to the last [`RECENT_PACKET_CAP`] decoded packets (oldest to newest).
    pub fn recent_packets(&self) -> Vec<XtPacket> {
        self.lock_state().recent.iter().cloned().collect()
    }

    /// Returns cumulative byte/frame/decode statistics.
    pub fn stats(&self) -> PacketTapStats {
        self.lock_state().stats
    }

    /// Returns the number of currently buffered (incomplete) bytes for `direction`.
    pub fn buffered_len(&self, direction: PacketDirection) -> usize {
        let state = self.lock_state();
        match direction {
            PacketDirection::Inbound => state.inbound_buf.len(),
            PacketDirection::Outbound => state.outbound_buf.len(),
        }
    }

    /// Clears partial stream buffers (e.g., on TCP reconnect) without clearing history.
    pub fn reset_streams(&self) {
        let mut state = self.lock_state();
        state.inbound_buf.clear();
        state.outbound_buf.clear();
        state.inbound_binary_mode = false;
        state.outbound_binary_mode = false;
    }

    /// Clears the recent packet diagnostics ring buffer.
    pub fn clear_history(&self) {
        self.lock_state().recent.clear();
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PacketTapState> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl PacketTapState {
    fn ingest_bytes(
        &mut self,
        direction: PacketDirection,
        mut chunk: &[u8],
        now_ms: u64,
    ) -> Vec<XtPacket> {
        let mut out = Vec::new();
        let mut stats = self.stats;
        let (buf, binary_mode) = match direction {
            PacketDirection::Inbound => (&mut self.inbound_buf, &mut self.inbound_binary_mode),
            PacketDirection::Outbound => (&mut self.outbound_buf, &mut self.outbound_binary_mode),
        };

        while !chunk.is_empty() {
            if buf.len().saturating_add(chunk.len()) <= MAX_STREAM_BUFFER_BYTES {
                buf.extend_from_slice(chunk);
                drain_frames(buf, binary_mode, direction, now_ms, &mut stats, &mut out);
                break;
            }

            // Adding the full remaining chunk would exceed the 4 MiB per-direction cap.
            // Prefer splitting at the next NUL frame boundary so healthy subsequent frames
            // survive an oversized/corrupted predecessor.
            if let Some(nul_pos) = chunk.iter().position(|&b| b == 0) {
                if buf.len().saturating_add(nul_pos) <= MAX_STREAM_BUFFER_BYTES {
                    buf.extend_from_slice(&chunk[..=nul_pos]);
                    drain_frames(buf, binary_mode, direction, now_ms, &mut stats, &mut out);
                } else {
                    buf.clear();
                    *binary_mode = false;
                    stats.buffer_overflows = stats.buffer_overflows.saturating_add(1);
                }
                chunk = &chunk[nul_pos + 1..];
                continue;
            }

            // No NUL delimiter in the remaining chunk. Check if a valid newline-delimited
            // frame fits before discarding the oversized partial buffer.
            if let Some(nl_pos) = chunk.iter().position(|&b| b == b'\n') {
                if buf.len().saturating_add(nl_pos + 1) <= MAX_STREAM_BUFFER_BYTES {
                    buf.extend_from_slice(&chunk[..=nl_pos]);
                    let before_len = buf.len();
                    drain_frames(buf, binary_mode, direction, now_ms, &mut stats, &mut out);
                    chunk = &chunk[nl_pos + 1..];
                    if buf.len() < before_len {
                        continue;
                    }
                }
            }

            // Stream has exceeded MAX_STREAM_BUFFER_BYTES with no valid delimiter; drop buffer.
            buf.clear();
            *binary_mode = false;
            stats.buffer_overflows = stats.buffer_overflows.saturating_add(1);
            break;
        }

        self.stats = stats;
        out
    }
}

fn drain_frames(
    buf: &mut Vec<u8>,
    binary_mode: &mut bool,
    direction: PacketDirection,
    now_ms: u64,
    stats: &mut PacketTapStats,
    out: &mut Vec<XtPacket>,
) {
    loop {
        if buf.is_empty() {
            break;
        }

        // Case 0: Once the TCP stream has entered Aoqi's binary length-prefixed framing
        // (`[u32_be len][payload]`), strictly honor the 4-byte length prefix regardless of
        // the inner payload type byte (0x00 SysHandler, 0x01/0x02/0x03 ExtHandler AMF3,
        // 0x04+ ExtBHandler protobuf) so non-AMF3 frames NEVER desync the stream!
        if *binary_mode {
            if buf.len() < 4 {
                break;
            }
            let payload_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if payload_len == 0 {
                buf.drain(..4);
                continue;
            }
            if payload_len > MAX_STREAM_BUFFER_BYTES {
                *binary_mode = false;
                buf.drain(..1);
                continue;
            }
            let total_len = 4 + payload_len;
            if buf.len() < total_len {
                break;
            }
            let frame: Vec<u8> = buf.drain(..total_len).collect();
            record_frame_count(direction, stats);
            if direction == PacketDirection::Inbound {
                if let Some(pkt) = decode_binary_amf3_frame(&frame[4..], direction, now_ms) {
                    stats.decoded_packets = stats.decoded_packets.saturating_add(1);
                    out.push(pkt);
                } else {
                    stats.ignored_frames = stats.ignored_frames.saturating_add(1);
                }
            } else {
                stats.ignored_frames = stats.ignored_frames.saturating_add(1);
            }
            continue;
        }

        // Case 1: Detect entry into Aoqi binary length-prefixed framing `[u32_be len][payload]`.
        // Valid binary frames up to 4 MiB start with 0x00 and a non-ASCII second byte (< 0x40).
        if buf[0] == 0 {
            if buf.len() < 4 {
                // Single stray NUL delimiter between text frames.
                if buf.len() == 1 {
                    buf.drain(..1);
                    continue;
                }
                break;
            }
            let payload_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            let looks_like_binary = payload_len >= 1
                && payload_len <= MAX_STREAM_BUFFER_BYTES
                && buf[1] < 0x40
                && match (direction, buf.get(4)) {
                    (PacketDirection::Inbound, Some(&flag)) => {
                        // Exclude stray NUL before XML/SmartFox text (`<`, `%`, `{`).
                        !matches!(flag, b'<' | b'%' | b'{')
                    }
                    (PacketDirection::Inbound, None) => true,
                    (PacketDirection::Outbound, _) => true,
                };

            if looks_like_binary {
                *binary_mode = true;
                continue;
            }

            // Not a valid binary length prefix -> drop the stray leading NUL byte.
            buf.drain(..1);
            continue;
        }

        // Case 2: SmartFoxServer / Flash XML NUL-delimited (`\0`) text frame.
        if let Some(nul_pos) = buf.iter().position(|&b| b == 0) {
            let frame: Vec<u8> = buf.drain(..=nul_pos).collect();
            let payload = &frame[..nul_pos];
            decode_nul_frame(payload, direction, now_ms, stats, out);
            continue;
        }

        // Case 3: Newline-delimited (`\n`) Xt text frames without NUL terminators.
        if let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
            let line_text = String::from_utf8_lossy(&buf[..nl_pos]);
            let trimmed = line_text.trim();
            if trimmed.is_empty() {
                buf.drain(..=nl_pos);
                continue;
            }
            match parse_xt_frame(trimmed, direction, now_ms) {
                Ok(pkt) => {
                    buf.drain(..=nl_pos);
                    record_frame_count(direction, stats);
                    stats.decoded_packets = stats.decoded_packets.saturating_add(1);
                    out.push(pkt);
                    continue;
                }
                Err(_) => break,
            }
        }

        break;
    }
}

fn decode_binary_amf3_frame(
    payload: &[u8],
    direction: PacketDirection,
    now_ms: u64,
) -> Option<XtPacket> {
    let val = decode_aoqi_binary_frame(payload)?;
    let (cmd, ext) = if let Some(obj) = val.as_object() {
        if let Some(c) = obj.get("_cmd").and_then(|v| v.as_str()) {
            let inferred = infer_extension_from_cmd(c);
            (c.to_owned(), inferred.to_owned())
        } else if obj.contains_key("lastLoginTime") || obj.contains_key("firstLogin") {
            ("login_ack".to_owned(), "LoginExtension".to_owned())
        } else if let Some(action) = obj.get("action").and_then(|v| v.as_str()) {
            (action.to_owned(), "SysExtension".to_owned())
        } else if obj.contains_key("info") {
            ("sys_info".to_owned(), "SysExtension".to_owned())
        } else if obj.contains_key("time") || obj.contains_key("serverTime") {
            ("server_time".to_owned(), "SysExtension".to_owned())
        } else {
            let first_key = obj
                .keys()
                .find(|k| !k.starts_with('_'))
                .cloned()
                .unwrap_or_else(|| "amf3_msg".to_owned());
            (first_key, "AoqiBinaryExtension".to_owned())
        }
    } else {
        ("amf3_value".to_owned(), "AoqiBinaryExtension".to_owned())
    };

    let raw_json = serde_json::to_string(&val).unwrap_or_default();
    let redacted = redact_sensitive(&raw_json);
    let preview = if redacted.chars().count() > 240 {
        let mut s: String = redacted.chars().take(239).collect();
        s.push('…');
        s
    } else {
        redacted
    };

    Some(XtPacket {
        direction,
        ext,
        cmd,
        room_id: None,
        params: val,
        raw_preview: preview,
        timestamp_ms: now_ms,
    })
}

fn decode_nul_frame(
    payload: &[u8],
    direction: PacketDirection,
    now_ms: u64,
    stats: &mut PacketTapStats,
    out: &mut Vec<XtPacket>,
) {
    let text = String::from_utf8_lossy(payload);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }

    record_frame_count(direction, stats);
    if let Ok(pkt) = parse_xt_frame(trimmed, direction, now_ms) {
        stats.decoded_packets = stats.decoded_packets.saturating_add(1);
        out.push(pkt);
        return;
    }

    // Fallback: a single NUL frame containing multiple newline-separated Xt records.
    if trimmed.contains('\n') {
        let mut decoded_any = false;
        for line in trimmed.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(pkt) = parse_xt_frame(line, direction, now_ms) {
                stats.decoded_packets = stats.decoded_packets.saturating_add(1);
                out.push(pkt);
                decoded_any = true;
            }
        }
        if decoded_any {
            return;
        }
    }

    stats.ignored_frames = stats.ignored_frames.saturating_add(1);
}

fn record_frame_count(direction: PacketDirection, stats: &mut PacketTapStats) {
    match direction {
        PacketDirection::Inbound => {
            stats.inbound_frames = stats.inbound_frames.saturating_add(1);
        }
        PacketDirection::Outbound => {
            stats.outbound_frames = stats.outbound_frames.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn reassembles_partial_nul_delimited_smartfox_chunks_in_both_directions() {
        let tap = PacketTap::new();
        let rx = tap.subscribe_channel();

        let p1 = tap.feed_inbound(b"%xt%TaskExtension%");
        assert!(p1.is_empty());
        assert!(tap.buffered_len(PacketDirection::Inbound) > 0);

        let p2 = tap.feed_inbound(b"6_4%1%{\"ok\":true}%\0{\"_cmd\":\"1019_1_0\",");
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].direction, PacketDirection::Inbound);
        assert_eq!(p2[0].ext, "TaskExtension");
        assert_eq!(p2[0].cmd, "6_4");
        assert_eq!(p2[0].room_id, Some(1));

        // Interleave an outbound packet without disturbing the partial inbound buffer.
        let out_pkts = tap.feed_outbound(
            b"{\"t\":\"xt\",\"b\":{\"x\":\"TaskExtension\",\"c\":\"6_0\",\"r\":-1,\"o\":{}}}\0",
        );
        assert_eq!(out_pkts.len(), 1);
        assert_eq!(out_pkts[0].direction, PacketDirection::Outbound);
        assert_eq!(out_pkts[0].cmd, "6_0");

        let p3 = tap.feed_inbound(b"\"ai\":4807,\"br\":{\"bi\":99}}\0");
        assert_eq!(p3.len(), 1);
        assert_eq!(p3[0].ext, "BattleExtension");
        assert_eq!(p3[0].cmd, "1019_1_0");
        assert_eq!(tap.buffered_len(PacketDirection::Inbound), 0);

        // Channel received all 3 packets in exact arrival order.
        let received: Vec<XtPacket> = (0..3).map(|_| rx.try_recv().unwrap()).collect();
        assert_eq!(received[0].cmd, "6_4");
        assert_eq!(received[1].cmd, "6_0");
        assert_eq!(received[2].cmd, "1019_1_0");
        assert_eq!(tap.recent_packets().len(), 3);
    }

    #[test]
    fn supports_newline_delimited_and_multiline_nul_frames_and_ignores_xml() {
        let tap = PacketTap::new();

        // Ignore SmartFox XML sys message cleanly, then decode newline-delimited frames.
        let pkts = tap.feed_inbound(
            b"<msg t='sys'><body action='apiOK' r='0'></body></msg>\0%xt%MailBoxExtension%62_1%-1%\n{\"_cmd\":\"16_24_1\",\"rank\":3}\n",
        );
        assert_eq!(pkts.len(), 2);
        assert_eq!(pkts[0].ext, "MailBoxExtension");
        assert_eq!(pkts[0].cmd, "62_1");
        assert_eq!(pkts[1].ext, "ArenaExtension");
        assert_eq!(pkts[1].cmd, "16_24_1");

        // Pretty-printed multiline JSON terminated by NUL stays buffered across `\n` until `\0`.
        assert!(tap.feed_inbound(b"{\n  \"_cmd\": \"1019_1_0\",\n").is_empty());
        let final_pkts = tap.feed_inbound(b"  \"win\": 1\n}\0");
        assert_eq!(final_pkts.len(), 1);
        assert_eq!(final_pkts[0].cmd, "1019_1_0");
        assert_eq!(tap.stats().ignored_frames, 1);
    }

    #[test]
    fn enforces_4mib_cap_on_corrupt_streams_and_recovers_cleanly() {
        let tap = PacketTap::new();
        let huge_garbage = vec![b'X'; MAX_STREAM_BUFFER_BYTES + 1024];
        let pkts = tap.feed_inbound(&huge_garbage);
        assert!(pkts.is_empty());
        assert_eq!(tap.buffered_len(PacketDirection::Inbound), 0);
        assert_eq!(tap.stats().buffer_overflows, 1);

        // Stream recovers cleanly for subsequent valid frames.
        let recovered = tap.feed_inbound(b"%xt%TaskExtension%6_0%-1%\0");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].cmd, "6_0");
    }

    #[test]
    fn caps_recent_ring_buffer_at_200_and_callback_can_reenter_safely() {
        let seen = Arc::new(AtomicUsize::new(0));
        let tap = PacketTap::new();
        let tap_for_cb = tap.clone();
        let seen_for_cb = Arc::clone(&seen);

        tap.add_listener(move |_pkt| {
            // Re-entering tap.stats() inside the callback must not deadlock.
            let _ = tap_for_cb.stats();
            seen_for_cb.fetch_add(1, Ordering::Relaxed);
        });

        let mut wire = Vec::new();
        for i in 0..230 {
            wire.extend_from_slice(format!("%xt%TaskExtension%6_{i}%-1%\0").as_bytes());
        }
        let decoded = tap.feed_inbound(&wire);
        assert_eq!(decoded.len(), 230);
        assert_eq!(seen.load(Ordering::Relaxed), 230);

        let recent = tap.recent_packets();
        assert_eq!(recent.len(), RECENT_PACKET_CAP);
        assert_eq!(recent[0].cmd, "6_30");
        assert_eq!(recent.last().unwrap().cmd, "6_229");
    }

    #[test]
    fn resyncs_when_oversized_prefix_precedes_valid_nul_frame_in_single_chunk() {
        let tap = PacketTap::new();
        let mut chunk = vec![b'Z'; MAX_STREAM_BUFFER_BYTES + 128];
        chunk.push(0);
        chunk.extend_from_slice(b"%xt%TaskExtension%6_9%2%{\"done\":true}%\0");

        let pkts = tap.feed_inbound(&chunk);
        assert_eq!(pkts.len(), 1);
        assert_eq!(pkts[0].cmd, "6_9");
        assert_eq!(pkts[0].room_id, Some(2));
        assert_eq!(tap.stats().buffer_overflows, 1);
        assert_eq!(tap.buffered_len(PacketDirection::Inbound), 0);
    }

    #[test]
    fn with_channel_reset_streams_and_clear_history_work_cleanly() {
        let (tx, rx) = mpsc::channel();
        let tap = PacketTap::with_channel(tx);

        // Buffer a partial frame, then simulate reconnect with reset_streams().
        assert!(tap.feed_outbound(b"%xt%TaskExtension%6_").is_empty());
        assert!(tap.buffered_len(PacketDirection::Outbound) > 0);
        tap.reset_streams();
        assert_eq!(tap.buffered_len(PacketDirection::Outbound), 0);

        // Feed a complete outbound frame after reset.
        let pkts = tap.feed_outbound(b"%xt%TaskExtension%6_1%-1%\0");
        assert_eq!(pkts.len(), 1);
        assert_eq!(rx.try_recv().unwrap().cmd, "6_1");
        assert_eq!(tap.recent_packets().len(), 1);

        tap.clear_history();
        assert!(tap.recent_packets().is_empty());
        assert_eq!(tap.stats().decoded_packets, 1);
    }

    #[test]
    fn decodes_policy_xml_followed_by_fragmented_live_aoqi_binary_amf3_frames() {
        let tap = PacketTap::new();
        let mut wire = Vec::new();
        // 1. Live Flash crossdomain XML handshake terminated by NUL.
        wire.extend_from_slice(
            b"<cross-domain-policy><allow-access-from domain=\"*\" to-ports=\"*\"/></cross-domain-policy>\0",
        );
        // 2. Live binary AMF3 frame: [u32_be len][0x01][AMF3 object {"_cmd":"6_0","ok":true}]
        let mut amf_payload = vec![0x01, 0x0a, 0x23, 0x01];
        amf_payload.push((4 << 1) | 1);
        amf_payload.extend_from_slice(b"_cmd");
        amf_payload.push((2 << 1) | 1);
        amf_payload.extend_from_slice(b"ok");
        amf_payload.push(0x06);
        amf_payload.push((3 << 1) | 1);
        amf_payload.extend_from_slice(b"6_0");
        amf_payload.push(0x03);
        wire.extend_from_slice(&(amf_payload.len() as u32).to_be_bytes());
        wire.extend_from_slice(&amf_payload);

        // Split right in the middle of the binary AMF3 frame to verify streaming reassembly.
        let split = wire.len() - 7;
        let first = tap.feed_inbound(&wire[..split]);
        assert!(first.is_empty());
        assert!(tap.buffered_len(PacketDirection::Inbound) > 0);

        let second = tap.feed_inbound(&wire[split..]);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].ext, "TaskExtension");
        assert_eq!(second[0].cmd, "6_0");
        assert_eq!(second[0].params["ok"], true);
        assert_eq!(tap.buffered_len(PacketDirection::Inbound), 0);
        assert_eq!(tap.stats().decoded_packets, 1);
        assert_eq!(tap.stats().ignored_frames, 1); // cross-domain-policy XML
    }

    #[test]
    fn binary_stream_stays_synchronized_across_non_amf3_syshandler_and_extb_frames() {
        let tap = PacketTap::new();
        let make_amf_cmd = |cmd: &str| {
            let mut amf_payload = vec![0x01, 0x0a, 0x13, 0x01];
            amf_payload.push((4 << 1) | 1);
            amf_payload.extend_from_slice(b"_cmd");
            amf_payload.push(0x06);
            amf_payload.push(((cmd.len() as u8) << 1) | 1);
            amf_payload.extend_from_slice(cmd.as_bytes());
            let mut frame = Vec::new();
            frame.extend_from_slice(&(amf_payload.len() as u32).to_be_bytes());
            frame.extend_from_slice(&amf_payload);
            frame
        };

        let mut wire = Vec::new();
        // Frame 1: Valid AMF3 ExtHandler packet (`6_0`)
        wire.extend_from_slice(&make_amf_cmd("6_0"));
        // Frame 2: Non-AMF3 SysHandler packet (flag 0x00) — must NOT desync stream!
        let sys_payload = vec![0x00, 0x12, 0x34, 0x00, 0x56, 0x78];
        wire.extend_from_slice(&(sys_payload.len() as u32).to_be_bytes());
        wire.extend_from_slice(&sys_payload);
        // Frame 3: Non-AMF3 ExtBHandler protobuf packet (flag 0x04) — must NOT desync stream!
        let extb_payload = vec![0x04, 0x08, 0x96, 0x01, 0x12, 0x03, b'a', b'b', b'c'];
        wire.extend_from_slice(&(extb_payload.len() as u32).to_be_bytes());
        wire.extend_from_slice(&extb_payload);
        // Frame 4: Valid AMF3 ExtHandler reply (`39_0`) AFTER non-AMF3 frames!
        wire.extend_from_slice(&make_amf_cmd("39_0"));

        let decoded = tap.feed_inbound(&wire);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].cmd, "6_0");
        assert_eq!(decoded[1].cmd, "39_0");
        assert_eq!(decoded[1].ext, "SignInExtension");
        assert_eq!(tap.stats().ignored_frames, 2);
        assert_eq!(tap.buffered_len(PacketDirection::Inbound), 0);
    }
}
