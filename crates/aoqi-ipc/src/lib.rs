//! Zero-bloat, ultra-low-latency authenticated loopback IPC crate for the Aoqi Legend suite.
//!
//! Uses length-prefixed UTF-8 JSON framing over `127.0.0.1` TCP with `TCP_NODELAY` and a
//! 256-bit random session token verified via constant-time comparison during the initial
//! `Hello`/`HelloAck` handshake.

mod client;
mod framing;
mod server;

use rand::Rng;

pub use aoqi_protocol::{EngineControlCmd, EngineEvent, IpcEnvelope};
pub use client::IpcClient;
pub use framing::{read_envelope, write_envelope, MAX_FRAME_BYTES};
pub use server::IpcServer;

/// Errors returned by `aoqi-ipc` framing, server, and client operations.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("IPC frame size {0} bytes exceeds limit of {MAX_FRAME_BYTES} bytes")]
    FrameTooLarge(usize),
    #[error("IPC authentication rejected: {0}")]
    AuthRejected(String),
    #[error("IPC peer disconnected")]
    Disconnected,
}

/// Generates a 256-bit (32-byte) cryptographically random session token encoded as
/// 64 lowercase hexadecimal characters.
pub fn generate_session_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Constant-time-like byte slice equality comparison to resist timing side-channels
/// during session token verification.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let ba = if i < a.len() { a[i] } else { 0 };
        let bb = if i < b.len() { b[i] } else { 0 };
        diff |= (ba ^ bb) as usize;
    }
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::io::Cursor;
    use std::net::TcpStream;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use aoqi_protocol::PerformancePreset;

    fn wait_until<F: Fn() -> bool>(timeout: Duration, pred: F) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        pred()
    }

    #[test]
    fn token_entropy_format_and_uniqueness() {
        let mut seen = HashSet::new();
        let mut hex_chars_observed = HashSet::new();

        for _ in 0..128 {
            let tok = generate_session_token();
            assert_eq!(tok.len(), 64, "token must be 64 hex chars (256-bit)");
            assert!(
                tok.bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "token must be strictly lowercase hex: {tok}"
            );
            for ch in tok.chars() {
                hex_chars_observed.insert(ch);
            }
            assert!(seen.insert(tok), "duplicate 256-bit token generated");
        }

        // Across 128 * 64 = 8192 nibbles, all 16 hex digits must appear.
        assert_eq!(hex_chars_observed.len(), 16);
    }

    #[test]
    fn constant_time_eq_semantics() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abcdef0123", b"abcdef0123"));
        assert!(!constant_time_eq(b"abcdef0123", b"abcdef0124"));
        assert!(!constant_time_eq(b"0bcdef0123", b"abcdef0123"));
        assert!(!constant_time_eq(b"short", b"shorter"));
        assert!(!constant_time_eq(b"longer_token", b"long"));
        assert!(!constant_time_eq(b"", b"a"));
    }

    #[test]
    fn framing_round_trip_envelopes() {
        let envelopes = vec![
            IpcEnvelope::Hello {
                token: generate_session_token(),
                client_role: "launcher".to_owned(),
            },
            IpcEnvelope::HelloAck {
                ok: true,
                reason: None,
            },
            IpcEnvelope::HelloAck {
                ok: false,
                reason: Some("bad token".to_owned()),
            },
            IpcEnvelope::Control(EngineControlCmd::Ping { seq: 999 }),
            IpcEnvelope::Control(EngineControlCmd::ApplyPreset {
                preset: PerformancePreset::Balanced,
            }),
            IpcEnvelope::Event(EngineEvent::Pong { seq: 999 }),
            IpcEnvelope::Event(EngineEvent::Log {
                level: "info".to_owned(),
                message: "hello 引擎".to_owned(),
            }),
        ];

        let mut wire = Vec::new();
        for env in &envelopes {
            write_envelope(&mut wire, env).expect("write_envelope should succeed");
        }

        let mut cursor = Cursor::new(wire);
        for expected in &envelopes {
            let decoded = read_envelope(&mut cursor).expect("read_envelope should succeed");
            let expected_json = serde_json::to_value(expected).unwrap();
            let decoded_json = serde_json::to_value(&decoded).unwrap();
            assert_eq!(expected_json, decoded_json);
        }

        // Next read at EOF must report Disconnected.
        let eof = read_envelope(&mut cursor);
        assert!(matches!(eof, Err(IpcError::Disconnected)));
    }

    #[test]
    fn framing_rejects_oversized_read_without_allocating() {
        let too_big = (MAX_FRAME_BYTES as u32) + 1;
        let mut cursor = Cursor::new(too_big.to_be_bytes());
        match read_envelope(&mut cursor) {
            Err(IpcError::FrameTooLarge(n)) => assert_eq!(n, MAX_FRAME_BYTES + 1),
            other => panic!("expected FrameTooLarge, got {other:?}"),
        }

        // Also test u32::MAX to guarantee no OOM panic.
        let mut max_cursor = Cursor::new(u32::MAX.to_be_bytes());
        match read_envelope(&mut max_cursor) {
            Err(IpcError::FrameTooLarge(n)) => assert_eq!(n, u32::MAX as usize),
            other => panic!("expected FrameTooLarge for u32::MAX, got {other:?}"),
        }
    }

    #[test]
    fn framing_rejects_oversized_write() {
        let huge = "x".repeat(MAX_FRAME_BYTES + 64);
        let env = IpcEnvelope::Event(EngineEvent::Log {
            level: "info".to_owned(),
            message: huge,
        });
        let mut sink = Vec::new();
        match write_envelope(&mut sink, &env) {
            Err(IpcError::FrameTooLarge(n)) => assert!(n > MAX_FRAME_BYTES),
            other => panic!("expected FrameTooLarge on write, got {other:?}"),
        }
        assert!(sink.is_empty(), "oversized write must not emit partial bytes");
    }

    #[test]
    fn framing_handles_truncated_and_corrupt_json() {
        // Truncated header (only 2 bytes).
        let mut short_hdr = Cursor::new(vec![0u8, 1u8]);
        assert!(matches!(
            read_envelope(&mut short_hdr),
            Err(IpcError::Disconnected)
        ));

        // Header declares 10 bytes, only 3 bytes follow.
        let mut short_body = Vec::new();
        short_body.extend_from_slice(&10u32.to_be_bytes());
        short_body.extend_from_slice(b"abc");
        assert!(matches!(
            read_envelope(&mut Cursor::new(short_body)),
            Err(IpcError::Disconnected)
        ));

        // Valid length prefix, invalid JSON payload.
        let bad_payload = b"{not valid json";
        let mut bad_frame = Vec::new();
        bad_frame.extend_from_slice(&(bad_payload.len() as u32).to_be_bytes());
        bad_frame.extend_from_slice(bad_payload);
        assert!(matches!(
            read_envelope(&mut Cursor::new(bad_frame)),
            Err(IpcError::Json(_))
        ));
    }

    #[test]
    fn valid_handshake_and_ping_pong_round_trip() {
        let token = generate_session_token();
        let server = IpcServer::bind(0, token.clone()).expect("server bind failed");
        assert_ne!(server.port(), 0);
        assert_eq!(server.token(), token);
        assert_eq!(server.connected_clients(), 0);

        let client =
            IpcClient::connect(server.port(), server.token(), "ui").expect("client connect failed");
        assert!(client.is_connected());
        assert_eq!(server.connected_clients(), 1);

        client
            .send_control(EngineControlCmd::Ping { seq: 42 })
            .expect("send Ping failed");

        let cmd = server
            .recv_control_timeout(Duration::from_secs(2))
            .expect("server did not receive Ping");
        match cmd {
            EngineControlCmd::Ping { seq } => {
                assert_eq!(seq, 42);
                server.broadcast_event(EngineEvent::Pong { seq });
            }
            other => panic!("expected Ping, got {other:?}"),
        }

        let ev = client
            .recv_event_timeout(Duration::from_secs(2))
            .expect("client did not receive Pong");
        match ev {
            EngineEvent::Pong { seq } => assert_eq!(seq, 42),
            other => panic!("expected Pong, got {other:?}"),
        }
    }

    #[test]
    fn handshake_rejects_bad_token_immediately() {
        let server = IpcServer::bind(0, generate_session_token()).expect("server bind failed");
        let wrong_token = generate_session_token();

        let err = IpcClient::connect(server.port(), &wrong_token, "rogue")
            .expect_err("connection with wrong token must be rejected");
        match err {
            IpcError::AuthRejected(reason) => {
                assert!(
                    reason.contains("token"),
                    "unexpected rejection reason: {reason}"
                );
            }
            other => panic!("expected AuthRejected, got {other:?}"),
        }

        assert_eq!(server.connected_clients(), 0);
    }

    #[test]
    fn handshake_rejects_non_hello_first_frame_and_drops_control() {
        let server = IpcServer::bind(0, generate_session_token()).expect("server bind failed");
        let mut raw =
            TcpStream::connect(("127.0.0.1", server.port())).expect("raw tcp connect failed");
        raw.set_nodelay(true).unwrap();
        raw.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        // Attempt to bypass authentication by sending a Control frame immediately.
        write_envelope(&mut raw, &IpcEnvelope::Control(EngineControlCmd::Shutdown))
            .expect("write control failed");

        let reply = read_envelope(&mut raw).expect("expected HelloAck rejection");
        match reply {
            IpcEnvelope::HelloAck { ok: false, reason } => {
                assert!(reason.is_some());
            }
            other => panic!("expected HelloAck(ok=false), got {other:?}"),
        }

        // Server must close the unauthorized socket and never enqueue the control command.
        assert!(matches!(
            read_envelope(&mut raw),
            Err(IpcError::Disconnected)
        ));
        assert!(server.try_recv_control().is_none());
        assert_eq!(server.connected_clients(), 0);
    }

    #[test]
    fn burst_100_messages_bidirectional_throughput() {
        const COUNT: u64 = 100;
        let server = IpcServer::bind(0, generate_session_token()).expect("server bind failed");
        let client = IpcClient::connect(server.port(), server.token(), "bench")
            .expect("client connect failed");

        let start = Instant::now();

        // Client -> Server 100-message burst.
        for seq in 0..COUNT {
            client
                .send_control(EngineControlCmd::Ping { seq })
                .expect("burst send failed");
        }
        for expected in 0..COUNT {
            match server.recv_control_timeout(Duration::from_secs(2)) {
                Some(EngineControlCmd::Ping { seq }) => assert_eq!(seq, expected),
                other => panic!("expected Ping({expected}), got {other:?}"),
            }
        }

        // Server -> Client 100-message burst.
        for seq in 0..COUNT {
            server.broadcast_event(EngineEvent::Pong { seq });
        }
        for expected in 0..COUNT {
            match client.recv_event_timeout(Duration::from_secs(2)) {
                Some(EngineEvent::Pong { seq }) => assert_eq!(seq, expected),
                other => panic!("expected Pong({expected}), got {other:?}"),
            }
        }

        assert!(
            start.elapsed() < Duration::from_secs(2),
            "200-frame round-trip burst was unexpectedly slow: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn multiple_concurrent_clients_control_broadcast_and_pruning() {
        const CLIENT_COUNT: usize = 5;
        const MSGS_PER_CLIENT: u64 = 20;

        let server = IpcServer::bind(0, generate_session_token()).expect("server bind failed");
        let port = server.port();
        let token = server.token().to_owned();

        // Connect 5 clients concurrently from separate threads.
        let mut connect_handles = Vec::new();
        for idx in 0..CLIENT_COUNT {
            let tok = token.clone();
            connect_handles.push(thread::spawn(move || {
                IpcClient::connect(port, &tok, &format!("client-{idx}")).expect("connect failed")
            }));
        }

        let mut clients: Vec<IpcClient> = connect_handles
            .into_iter()
            .map(|h| h.join().expect("connect thread panicked"))
            .collect();

        assert_eq!(server.connected_clients(), CLIENT_COUNT);

        // Each client sends 20 uniquely tagged Ping messages concurrently.
        let clients_arc: Vec<Arc<IpcClient>> = clients.drain(..).map(Arc::new).collect();
        let mut send_handles = Vec::new();
        for (c_idx, cli) in clients_arc.iter().enumerate() {
            let cli = Arc::clone(cli);
            send_handles.push(thread::spawn(move || {
                for m in 0..MSGS_PER_CLIENT {
                    let seq = (c_idx as u64) * 1000 + m;
                    cli.send_control(EngineControlCmd::Ping { seq })
                        .expect("concurrent send failed");
                }
            }));
        }
        for h in send_handles {
            h.join().expect("sender thread panicked");
        }

        // Server receives all CLIENT_COUNT * MSGS_PER_CLIENT commands.
        let mut received_seqs = HashSet::new();
        for _ in 0..(CLIENT_COUNT as u64 * MSGS_PER_CLIENT) {
            match server.recv_control_timeout(Duration::from_secs(2)) {
                Some(EngineControlCmd::Ping { seq }) => {
                    assert!(received_seqs.insert(seq), "duplicate seq {seq}");
                }
                other => panic!("expected Ping, got {other:?}"),
            }
        }
        assert_eq!(
            received_seqs.len(),
            CLIENT_COUNT * MSGS_PER_CLIENT as usize
        );

        // Server broadcasts an event; every client must receive it.
        server.broadcast_event(EngineEvent::Ready {
            gpu_adapter: "TestAdapter".to_owned(),
            gpu_backend: "Vulkan".to_owned(),
            swf_url: "https://aoqi.example/main.swf".to_owned(),
        });
        for cli in &clients_arc {
            match cli.recv_event_timeout(Duration::from_secs(2)) {
                Some(EngineEvent::Ready { gpu_adapter, .. }) => {
                    assert_eq!(gpu_adapter, "TestAdapter");
                }
                other => panic!("expected Ready event, got {other:?}"),
            }
        }

        // Drop 2 clients and verify server prunes them cleanly while keeping the remaining 3.
        let mut live_clients: Vec<IpcClient> = clients_arc
            .into_iter()
            .map(|a| Arc::try_unwrap(a).expect("sole owner"))
            .collect();
        live_clients.truncate(3);

        assert!(
            wait_until(Duration::from_secs(2), || server.connected_clients() == 3),
            "expected server to prune dropped clients down to 3, got {}",
            server.connected_clients()
        );

        server.broadcast_event(EngineEvent::Pong { seq: 777 });
        for cli in &live_clients {
            match cli.recv_event_timeout(Duration::from_secs(2)) {
                Some(EngineEvent::Pong { seq }) => assert_eq!(seq, 777),
                other => panic!("remaining client missed broadcast: {other:?}"),
            }
        }
    }

    #[test]
    fn clean_server_shutdown_and_drop_unblocks_clients_and_rogue_sockets() {
        let mut server = IpcServer::bind(0, generate_session_token()).expect("server bind failed");
        let client = IpcClient::connect(server.port(), server.token(), "ui")
            .expect("client connect failed");

        // Also open a silent unauthenticated socket stalled mid-handshake.
        let _rogue_silent =
            TcpStream::connect(("127.0.0.1", server.port())).expect("rogue connect failed");
        thread::sleep(Duration::from_millis(20));

        let start = Instant::now();
        server.shutdown();
        // Calling shutdown twice + Drop must be idempotent and instant.
        server.shutdown();
        drop(server);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "server shutdown hung: {:?}",
            start.elapsed()
        );

        assert!(
            wait_until(Duration::from_secs(2), || !client.is_connected()),
            "client should detect server disconnect"
        );
        assert!(matches!(
            client.send_control(EngineControlCmd::TriggerGcAndTrim),
            Err(IpcError::Disconnected)
        ));
    }

    #[test]
    fn clean_client_drop_and_try_recv_nonblocking() {
        let server = IpcServer::bind(0, generate_session_token()).expect("server bind failed");
        assert!(server.try_recv_control().is_none());

        let client = IpcClient::connect(server.port(), server.token(), "cli")
            .expect("client connect failed");
        assert!(client.try_recv_event().is_none());
        assert_eq!(server.connected_clients(), 1);

        let start = Instant::now();
        drop(client);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "client drop hung: {:?}",
            start.elapsed()
        );

        assert!(
            wait_until(Duration::from_secs(2), || server.connected_clients() == 0),
            "server did not observe client disconnect"
        );
    }

    #[test]
    fn immediate_bind_and_drop_never_hangs() {
        let start = Instant::now();
        for _ in 0..10 {
            let server = IpcServer::bind(0, generate_session_token()).expect("bind failed");
            assert_ne!(server.port(), 0);
            drop(server);
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "repeated bind+drop took too long: {:?}",
            start.elapsed()
        );
    }
}
