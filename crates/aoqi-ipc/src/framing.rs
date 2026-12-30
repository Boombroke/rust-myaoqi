use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use aoqi_protocol::IpcEnvelope;

use crate::IpcError;

/// Maximum serialized JSON payload size for a single IPC frame (16 MiB).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Maps low-level I/O errors that signify a closed/reset connection into [`IpcError::Disconnected`].
#[inline]
pub(crate) fn map_io_err(err: std::io::Error) -> IpcError {
    match err.kind() {
        ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe => IpcError::Disconnected,
        _ => IpcError::Io(err),
    }
}

/// Encodes an [`IpcEnvelope`] into a single length-prefixed wire buffer
/// (`[4-byte big-endian u32 length][UTF-8 JSON bytes]`).
pub(crate) fn encode_envelope(env: &IpcEnvelope) -> Result<Vec<u8>, IpcError> {
    let mut frame = Vec::with_capacity(256);
    frame.extend_from_slice(&[0u8; 4]);
    serde_json::to_writer(&mut frame, env)?;
    let payload_len = frame.len() - 4;
    if payload_len > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge(payload_len));
    }
    let len_be = (payload_len as u32).to_be_bytes();
    frame[..4].copy_from_slice(&len_be);
    Ok(frame)
}

/// Writes a single length-prefixed [`IpcEnvelope`] to `writer` and flushes.
///
/// Wire format: 4-byte big-endian `u32` payload length followed by UTF-8 JSON bytes.
/// Header and payload are emitted in a single `write_all` call for minimal TCP latency.
pub fn write_envelope<W: Write>(writer: &mut W, env: &IpcEnvelope) -> Result<(), IpcError> {
    let frame = encode_envelope(env)?;
    writer.write_all(&frame).map_err(map_io_err)?;
    writer.flush().map_err(map_io_err)?;
    Ok(())
}

/// Reads a single length-prefixed [`IpcEnvelope`] from `reader`.
///
/// Rejects any frame whose declared payload length exceeds [`MAX_FRAME_BYTES`]
/// before allocating the payload buffer.
pub fn read_envelope<R: Read>(reader: &mut R) -> Result<IpcEnvelope, IpcError> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).map_err(map_io_err)?;
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge(payload_len));
    }
    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload).map_err(map_io_err)?;
    let env = serde_json::from_slice(&payload)?;
    Ok(env)
}

/// Reads exact bytes into `buf` while tolerating `WouldBlock`/`TimedOut` socket
/// timeouts without losing partial progress, checking `shutdown` and an optional `deadline`.
fn read_exact_interruptible<R: Read>(
    reader: &mut R,
    mut buf: &mut [u8],
    shutdown: &AtomicBool,
    deadline: Option<Instant>,
) -> Result<(), IpcError> {
    while !buf.is_empty() {
        if shutdown.load(Ordering::Acquire) {
            return Err(IpcError::Disconnected);
        }
        if let Some(limit) = deadline {
            if Instant::now() >= limit {
                return Err(IpcError::Io(std::io::Error::new(
                    ErrorKind::TimedOut,
                    "IPC read deadline exceeded",
                )));
            }
        }
        match reader.read(buf) {
            Ok(0) => return Err(IpcError::Disconnected),
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                continue;
            }
            Err(e) => return Err(map_io_err(e)),
        }
    }
    Ok(())
}

/// Interruptible variant of [`read_envelope`] for background reader threads whose
/// underlying `TcpStream` has a short read timeout set.
pub(crate) fn read_envelope_interruptible<R: Read>(
    reader: &mut R,
    shutdown: &AtomicBool,
    deadline: Option<Instant>,
) -> Result<IpcEnvelope, IpcError> {
    let mut len_buf = [0u8; 4];
    read_exact_interruptible(reader, &mut len_buf, shutdown, deadline)?;
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge(payload_len));
    }
    let mut payload = vec![0u8; payload_len];
    read_exact_interruptible(reader, &mut payload, shutdown, deadline)?;
    let env = serde_json::from_slice(&payload)?;
    Ok(env)
}
