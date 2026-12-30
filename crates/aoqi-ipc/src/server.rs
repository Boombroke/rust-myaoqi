use std::collections::HashMap;
use std::fmt;
use std::io::{BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use aoqi_protocol::{EngineControlCmd, EngineEvent, IpcEnvelope};

use crate::framing::{encode_envelope, map_io_err, read_envelope_interruptible, write_envelope};
use crate::{constant_time_eq, IpcError};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const READ_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CLIENTS: usize = 128;

struct ClientSink {
    id: u64,
    writer: Arc<Mutex<TcpStream>>,
    shutdown_handle: Arc<TcpStream>,
}

struct ServerState {
    token: String,
    shutdown: AtomicBool,
    next_client_id: AtomicU64,
    /// All live authenticated client sinks keyed by client ID.
    clients: Mutex<HashMap<u64, ClientSink>>,
    /// All active connection handles (including pre-handshake sockets) so `shutdown()`
    /// immediately unblocks every reader thread.
    active_sockets: Mutex<HashMap<u64, Arc<TcpStream>>>,
    /// Spawned client handler threads; reaped periodically and joined on shutdown.
    client_threads: Mutex<Vec<JoinHandle<()>>>,
    control_tx: mpsc::Sender<EngineControlCmd>,
}

/// Threaded loopback TCP IPC server (`127.0.0.1:<port>`) with token authentication.
pub struct IpcServer {
    port: u16,
    state: Arc<ServerState>,
    control_rx: Mutex<mpsc::Receiver<EngineControlCmd>>,
    listener_keepalive: Option<TcpListener>,
    acceptor: Option<JoinHandle<()>>,
}

impl fmt::Debug for IpcServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IpcServer")
            .field("port", &self.port)
            .field("connected_clients", &self.connected_clients())
            .field("shutdown", &self.state.shutdown.load(Ordering::Acquire))
            .finish()
    }
}

impl IpcServer {
    /// Binds a loopback IPC server on `127.0.0.1:<port>` (pass `0` to auto-assign an
    /// ephemeral port) and starts accepting authenticated client connections in the background.
    pub fn bind(port: u16, token: String) -> Result<Self, IpcError> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let listener = TcpListener::bind(addr)?;
        let bound_port = listener.local_addr()?.port();
        let listener_keepalive = listener.try_clone()?;

        let (control_tx, control_rx) = mpsc::channel();
        let state = Arc::new(ServerState {
            token,
            shutdown: AtomicBool::new(false),
            next_client_id: AtomicU64::new(1),
            clients: Mutex::new(HashMap::new()),
            active_sockets: Mutex::new(HashMap::new()),
            client_threads: Mutex::new(Vec::new()),
            control_tx,
        });

        let accept_state = Arc::clone(&state);
        let acceptor = thread::Builder::new()
            .name("aoqi-ipc-accept".to_owned())
            .spawn(move || accept_loop(listener, accept_state))?;

        Ok(Self {
            port: bound_port,
            state,
            control_rx: Mutex::new(control_rx),
            listener_keepalive: Some(listener_keepalive),
            acceptor: Some(acceptor),
        })
    }

    /// Returns the local TCP port this server is bound to.
    #[inline]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns the session authentication token required from connecting clients.
    #[inline]
    pub fn token(&self) -> &str {
        &self.state.token
    }

    /// Non-blocking receive of the next [`EngineControlCmd`] from any authenticated client.
    pub fn try_recv_control(&self) -> Option<EngineControlCmd> {
        let rx = match self.control_rx.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        rx.try_recv().ok()
    }

    /// Waits up to `timeout` for the next [`EngineControlCmd`] from any authenticated client.
    pub fn recv_control_timeout(&self, timeout: Duration) -> Option<EngineControlCmd> {
        let rx = match self.control_rx.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        rx.recv_timeout(timeout).ok()
    }

    /// Broadcasts `event` as [`IpcEnvelope::Event`] to all live authenticated clients,
    /// pruning any disconnected clients cleanly.
    pub fn broadcast_event(&self, event: EngineEvent) {
        let snapshot: Vec<(u64, Arc<Mutex<TcpStream>>, Arc<TcpStream>)> = {
            let clients = match self.state.clients.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if clients.is_empty() {
                return;
            }
            clients
                .values()
                .map(|sink| {
                    (
                        sink.id,
                        Arc::clone(&sink.writer),
                        Arc::clone(&sink.shutdown_handle),
                    )
                })
                .collect()
        };

        if snapshot.is_empty() {
            return;
        }

        let frame = match encode_envelope(&IpcEnvelope::Event(event)) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };

        let mut dead_ids = Vec::new();
        for (id, writer_arc, shutdown_handle) in snapshot {
            let write_res = {
                let mut writer = match writer_arc.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                writer
                    .write_all(&frame)
                    .and_then(|_| writer.flush())
                    .map_err(map_io_err)
            };

            if write_res.is_err() {
                dead_ids.push(id);
                let _ = shutdown_handle.shutdown(Shutdown::Both);
            }
        }

        if !dead_ids.is_empty() {
            let mut clients = match self.state.clients.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            for id in dead_ids {
                clients.remove(&id);
            }
        }
    }

    /// Returns the number of currently authenticated live clients.
    pub fn connected_clients(&self) -> usize {
        let clients = match self.state.clients.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        clients.len()
    }

    /// Stops accepting new connections, disconnects all active clients, and joins all
    /// background threads cleanly without hanging. Safe to call more than once.
    pub fn shutdown(&mut self) {
        if self.state.shutdown.swap(true, Ordering::SeqCst) {
            return;
        }

        // Wake the blocking `TcpListener::accept` immediately with a loopback connect.
        // Because `listener_keepalive` keeps the OS listen socket open until the acceptor
        // joins, this connect completes instantaneously (< 1ms) even if `accept_loop` has
        // already exited — avoiding Windows' slow closed-port TCP SYN retry timeout.
        let wake_addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let wake_stream = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(200));

        if let Some(handle) = self.acceptor.take() {
            let _ = handle.join();
        }
        drop(wake_stream);
        self.listener_keepalive = None;

        // Shut down every active socket (including in-flight handshakes) to unblock readers.
        let sockets: Vec<Arc<TcpStream>> = {
            let mut active = match self.state.active_sockets.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            active.drain().map(|(_, s)| s).collect()
        };
        for sock in sockets {
            let _ = sock.shutdown(Shutdown::Both);
        }

        {
            let mut clients = match self.state.clients.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            clients.clear();
        }

        // Join all remaining client handler threads.
        let handles: Vec<JoinHandle<()>> = {
            let mut threads = match self.state.client_threads.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            std::mem::take(&mut *threads)
        };
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn reap_finished_threads(state: &ServerState) {
    let mut finished = Vec::new();
    {
        let mut threads = match state.client_threads.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut i = 0;
        while i < threads.len() {
            if threads[i].is_finished() {
                finished.push(threads.swap_remove(i));
            } else {
                i += 1;
            }
        }
    }
    for handle in finished {
        let _ = handle.join();
    }
}

fn accept_loop(listener: TcpListener, state: Arc<ServerState>) {
    while !state.shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                if state.shutdown.load(Ordering::Acquire) {
                    let _ = stream.shutdown(Shutdown::Both);
                    break;
                }

                reap_finished_threads(&state);

                let id = state.next_client_id.fetch_add(1, Ordering::Relaxed);
                let active_count = {
                    let active = match state.active_sockets.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    active.len()
                };

                if active_count >= MAX_CLIENTS {
                    let mut reject_stream = stream;
                    let _ = reject_stream.set_nodelay(true);
                    let _ = reject_stream.set_write_timeout(Some(WRITE_TIMEOUT));
                    let _ = write_envelope(
                        &mut reject_stream,
                        &IpcEnvelope::HelloAck {
                            ok: false,
                            reason: Some("server client limit reached".to_owned()),
                        },
                    );
                    let _ = reject_stream.shutdown(Shutdown::Write);
                    continue;
                }

                let shutdown_handle = match stream.try_clone() {
                    Ok(h) => Arc::new(h),
                    Err(_) => {
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                };
                {
                    let mut active = match state.active_sockets.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    active.insert(id, Arc::clone(&shutdown_handle));
                }

                let client_state = Arc::clone(&state);
                match thread::Builder::new()
                    .name(format!("aoqi-ipc-srv-{id}"))
                    .spawn(move || handle_client(id, stream, shutdown_handle, client_state))
                {
                    Ok(handle) => {
                        let mut threads = match state.client_threads.lock() {
                            Ok(guard) => guard,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        threads.push(handle);
                    }
                    Err(_) => {
                        let mut active = match state.active_sockets.lock() {
                            Ok(guard) => guard,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        if let Some(sock) = active.remove(&id) {
                            let _ = sock.shutdown(Shutdown::Both);
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                if state.shutdown.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn handle_client(
    id: u64,
    stream: TcpStream,
    shutdown_handle: Arc<TcpStream>,
    state: Arc<ServerState>,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(READ_POLL_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));

    let cleanup = |state: &ServerState, id: u64| {
        {
            let mut clients = match state.clients.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            clients.remove(&id);
        }
        {
            let mut active = match state.active_sockets.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(sock) = active.remove(&id) {
                let _ = sock.shutdown(Shutdown::Both);
            }
        }
    };

    let writer_stream = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => {
            cleanup(&state, id);
            return;
        }
    };

    let mut reader = BufReader::new(stream);

    // Step 1: Validate handshake within HANDSHAKE_TIMEOUT.
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let first_frame = match read_envelope_interruptible(&mut reader, &state.shutdown, Some(deadline))
    {
        Ok(env) => env,
        Err(_) => {
            cleanup(&state, id);
            return;
        }
    };

    let writer_arc = Arc::new(Mutex::new(writer_stream));

    match first_frame {
        IpcEnvelope::Hello {
            token,
            client_role: _,
        } => {
            if !constant_time_eq(token.as_bytes(), state.token.as_bytes()) {
                let mut writer = match writer_arc.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                let _ = write_envelope(
                    &mut *writer,
                    &IpcEnvelope::HelloAck {
                        ok: false,
                        reason: Some("invalid session token".to_owned()),
                    },
                );
                // Clean FIN so Windows clients reliably read HelloAck before seeing EOF.
                let _ = writer.shutdown(Shutdown::Write);
                drop(writer);
                cleanup(&state, id);
                return;
            }
        }
        _ => {
            let mut writer = match writer_arc.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let _ = write_envelope(
                &mut *writer,
                &IpcEnvelope::HelloAck {
                    ok: false,
                    reason: Some("expected hello handshake".to_owned()),
                },
            );
            let _ = writer.shutdown(Shutdown::Write);
            drop(writer);
            cleanup(&state, id);
            return;
        }
    }

    // Step 2: Register client BEFORE sending HelloAck while holding writer lock so:
    // - `connected_clients()` is already updated when client's `connect()` returns, and
    // - no broadcast event can be written onto the wire ahead of `HelloAck`.
    {
        let mut writer = match writer_arc.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        if state.shutdown.load(Ordering::Acquire) {
            drop(writer);
            cleanup(&state, id);
            return;
        }

        {
            let mut clients = match state.clients.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            clients.insert(
                id,
                ClientSink {
                    id,
                    writer: Arc::clone(&writer_arc),
                    shutdown_handle,
                },
            );
        }

        if write_envelope(
            &mut *writer,
            &IpcEnvelope::HelloAck {
                ok: true,
                reason: None,
            },
        )
        .is_err()
        {
            drop(writer);
            cleanup(&state, id);
            return;
        }
    }

    // Step 3: Authenticated control message receive loop.
    while !state.shutdown.load(Ordering::Acquire) {
        match read_envelope_interruptible(&mut reader, &state.shutdown, None) {
            Ok(IpcEnvelope::Control(cmd)) => {
                if state.control_tx.send(cmd).is_err() {
                    break;
                }
            }
            Ok(_) => {
                // Ignore non-control envelopes after authentication.
            }
            Err(_) => break,
        }
    }

    cleanup(&state, id);
}
