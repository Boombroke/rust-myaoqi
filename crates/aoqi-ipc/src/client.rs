use std::fmt;
use std::io::BufReader;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use aoqi_protocol::{EngineControlCmd, EngineEvent, IpcEnvelope};

use crate::framing::{read_envelope, read_envelope_interruptible, write_envelope};
use crate::IpcError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const READ_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Authenticated loopback TCP IPC client connected to an [`crate::IpcServer`].
pub struct IpcClient {
    writer: Mutex<TcpStream>,
    shutdown_handle: TcpStream,
    event_rx: Mutex<mpsc::Receiver<EngineEvent>>,
    connected: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    reader_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for IpcClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IpcClient")
            .field("connected", &self.is_connected())
            .finish()
    }
}

impl IpcClient {
    /// Connects to `127.0.0.1:<port>` with `TCP_NODELAY`, performs the `Hello`/`HelloAck`
    /// token handshake, and spawns a background reader thread to receive [`EngineEvent`]s.
    pub fn connect(port: u16, token: &str, client_role: &str) -> Result<Self, IpcError> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;

        write_envelope(
            &mut stream,
            &IpcEnvelope::Hello {
                token: token.to_owned(),
                client_role: client_role.to_owned(),
            },
        )?;

        let writer_stream = stream.try_clone()?;
        let shutdown_handle = stream.try_clone()?;
        let mut reader = BufReader::new(stream);

        match read_envelope(&mut reader)? {
            IpcEnvelope::HelloAck { ok: true, .. } => {}
            IpcEnvelope::HelloAck { ok: false, reason } => {
                let _ = shutdown_handle.shutdown(Shutdown::Both);
                return Err(IpcError::AuthRejected(
                    reason.unwrap_or_else(|| "authentication rejected".to_owned()),
                ));
            }
            _ => {
                let _ = shutdown_handle.shutdown(Shutdown::Both);
                return Err(IpcError::AuthRejected(
                    "unexpected handshake response".to_owned(),
                ));
            }
        }

        // Switch timeouts to steady-state values after handshake succeeds.
        reader.get_ref().set_read_timeout(Some(READ_POLL_TIMEOUT))?;
        writer_stream.set_write_timeout(Some(WRITE_TIMEOUT))?;

        let (event_tx, event_rx) = mpsc::channel();
        let connected = Arc::new(AtomicBool::new(true));
        let shutdown = Arc::new(AtomicBool::new(false));

        let reader_connected = Arc::clone(&connected);
        let reader_shutdown = Arc::clone(&shutdown);
        let reader_thread = thread::Builder::new()
            .name("aoqi-ipc-cli-read".to_owned())
            .spawn(move || {
                while !reader_shutdown.load(Ordering::Acquire) {
                    match read_envelope_interruptible(&mut reader, &reader_shutdown, None) {
                        Ok(IpcEnvelope::Event(ev)) => {
                            if event_tx.send(ev).is_err() {
                                break;
                            }
                        }
                        Ok(_) => {
                            // Ignore non-event envelopes from server.
                        }
                        Err(_) => break,
                    }
                }
                reader_connected.store(false, Ordering::Release);
            })?;

        Ok(Self {
            writer: Mutex::new(writer_stream),
            shutdown_handle,
            event_rx: Mutex::new(event_rx),
            connected,
            shutdown,
            reader_thread: Some(reader_thread),
        })
    }

    /// Sends an [`EngineControlCmd`] wrapped in [`IpcEnvelope::Control`] to the server.
    pub fn send_control(&self, cmd: EngineControlCmd) -> Result<(), IpcError> {
        if !self.is_connected() {
            return Err(IpcError::Disconnected);
        }

        let mut writer = match self.writer.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        let res = write_envelope(&mut *writer, &IpcEnvelope::Control(cmd));
        if matches!(res, Err(IpcError::Disconnected)) {
            self.connected.store(false, Ordering::Release);
        }
        res
    }

    /// Non-blocking receive of the next [`EngineEvent`] pushed by the server.
    pub fn try_recv_event(&self) -> Option<EngineEvent> {
        let rx = match self.event_rx.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        rx.try_recv().ok()
    }

    /// Waits up to `timeout` for the next [`EngineEvent`] pushed by the server.
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<EngineEvent> {
        let rx = match self.event_rx.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        rx.recv_timeout(timeout).ok()
    }

    /// Returns `true` if the underlying connection to the IPC server is still live.
    #[inline]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.connected.store(false, Ordering::SeqCst);
        let _ = self.shutdown_handle.shutdown(Shutdown::Both);
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}
