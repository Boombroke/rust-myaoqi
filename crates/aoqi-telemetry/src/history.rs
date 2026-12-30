use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use aoqi_protocol::{EngineState, TelemetrySnapshot};

use crate::redact::redact_sensitive;
use crate::rotate::{rotate_file, rotate_if_needed};
use crate::time::unix_millis;

/// Maximum number of telemetry samples kept in memory for UI sparklines.
pub const TELEMETRY_HISTORY_CAP: usize = 180;

/// CSV telemetry filename written inside `logs_dir` when CSV logging is enabled.
pub const MEMORY_CSV_FILE_NAME: &str = "memory.csv";

/// Header line written at the top of every `memory.csv` file.
pub const MEMORY_CSV_HEADER: &str =
    "unix_ms,uptime_s,state,pid,private_mb,working_set_mb,peak_private_mb,peak_working_set_mb,fps,cache_hits,cache_misses\n";

const BYTES_PER_MIB_U64: u64 = 1024 * 1024;
const BYTES_PER_MIB_F64: f64 = 1024.0 * 1024.0;

/// Thread-safe, cloneable ring buffer of recent [`TelemetrySnapshot`] points
/// (capped at 180 samples) with sparkline series extractors and optional
/// bounded `memory.csv` recording.
#[derive(Clone)]
pub struct TelemetryHistory {
    inner: Arc<Mutex<HistoryInner>>,
}

struct HistoryInner {
    samples: VecDeque<TelemetrySnapshot>,
    csv: Option<CsvWriter>,
}

struct CsvWriter {
    path: PathBuf,
    max_bytes: u64,
    written_bytes: u64,
    file: Option<File>,
}

impl fmt::Debug for TelemetryHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelemetryHistory")
            .field("len", &self.len())
            .finish()
    }
}

impl Default for TelemetryHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryHistory {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HistoryInner {
                samples: VecDeque::with_capacity(TELEMETRY_HISTORY_CAP),
                csv: None,
            })),
        }
    }

    /// Appends a telemetry snapshot to the ring buffer (keeping the latest 180
    /// points) and writes a row to `memory.csv` if CSV logging is enabled.
    pub fn push(&self, mut snap: TelemetrySnapshot) {
        if !snap.last_message.is_empty() {
            snap.last_message = redact_sensitive(&snap.last_message);
        }
        if let Some(err) = snap.last_error.as_deref() {
            snap.last_error = Some(redact_sensitive(err));
        }

        if let Ok(mut inner) = self.inner.lock() {
            if let Some(csv) = inner.csv.as_mut() {
                csv.append_snapshot(&snap);
            }
            if inner.samples.len() >= TELEMETRY_HISTORY_CAP {
                inner.samples.pop_front();
            }
            inner.samples.push_back(snap);
        }
    }

    /// Returns the most recent snapshot, or [`TelemetrySnapshot::default()`] if empty.
    pub fn latest(&self) -> TelemetrySnapshot {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.samples.back().cloned())
            .unwrap_or_default()
    }

    /// Returns all buffered snapshots from oldest to newest (at most 180).
    pub fn history(&self) -> Vec<TelemetrySnapshot> {
        self.inner
            .lock()
            .map(|g| g.samples.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Number of snapshots currently stored in the ring buffer.
    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.samples.len()).unwrap_or(0)
    }

    /// Returns `true` if no snapshots have been pushed yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clears the in-memory ring buffer without affecting CSV configuration.
    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.samples.clear();
        }
    }

    /// Private working RAM series in MiB for UI sparklines (oldest to newest).
    pub fn ram_mb_series(&self) -> Vec<f32> {
        self.inner
            .lock()
            .map(|g| {
                g.samples
                    .iter()
                    .map(|s| bytes_to_mb_f32(s.memory.private_bytes))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Process working-set memory series in MiB for UI sparklines (oldest to newest).
    pub fn working_set_mb_series(&self) -> Vec<f32> {
        self.inner
            .lock()
            .map(|g| {
                g.samples
                    .iter()
                    .map(|s| bytes_to_mb_f32(s.memory.working_set_bytes))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Frame-rate (FPS) series for UI sparklines (oldest to newest).
    pub fn fps_series(&self) -> Vec<f32> {
        self.inner
            .lock()
            .map(|g| g.samples.iter().map(|s| s.fps).collect())
            .unwrap_or_default()
    }

    /// Enables bounded CSV logging to `<logs_dir>/memory.csv`, rotating to
    /// `memory.csv.1` whenever the active file exceeds `max_mb` MiB (minimum 1 MiB).
    pub fn enable_csv(&self, logs_dir: &Path, max_mb: u64) -> io::Result<()> {
        let max_bytes = max_mb.max(1).saturating_mul(BYTES_PER_MIB_U64);
        self.enable_csv_with_max_bytes(logs_dir, max_bytes)
    }

    /// Enables bounded CSV logging with an explicit byte rotation threshold
    /// (minimum 1 byte).
    pub fn enable_csv_with_max_bytes(&self, logs_dir: &Path, max_bytes: u64) -> io::Result<()> {
        fs::create_dir_all(logs_dir)?;
        let limit = max_bytes.max(1);
        let path = logs_dir.join(MEMORY_CSV_FILE_NAME);
        let writer = CsvWriter::open(path, limit)?;
        if let Ok(mut inner) = self.inner.lock() {
            inner.csv = Some(writer);
        }
        Ok(())
    }

    /// Disables CSV recording and closes the active `memory.csv` file handle.
    pub fn disable_csv(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.csv.take();
        }
    }

    /// Checks whether the active `memory.csv` exceeds its byte limit and rotates
    /// it to `memory.csv.1` if needed.
    pub fn maintain_csv(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(csv) = inner.csv.as_mut() {
                csv.rotate_if_over_limit();
            }
        }
    }
}

impl CsvWriter {
    fn open(path: PathBuf, max_bytes: u64) -> io::Result<Self> {
        rotate_if_needed(&path, max_bytes)?;
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        let mut written_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        if written_bytes == 0 {
            file.write_all(MEMORY_CSV_HEADER.as_bytes())?;
            file.flush()?;
            written_bytes = MEMORY_CSV_HEADER.len() as u64;
        }
        Ok(Self {
            path,
            max_bytes,
            written_bytes,
            file: Some(file),
        })
    }

    fn append_snapshot(&mut self, snap: &TelemetrySnapshot) {
        let row = format_csv_row(snap);
        let header_len = MEMORY_CSV_HEADER.len() as u64;
        if self.written_bytes > header_len
            && self.written_bytes.saturating_add(row.len() as u64) > self.max_bytes
        {
            self.rotate_now();
        }
        if let Some(file) = self.file.as_mut() {
            if file.write_all(row.as_bytes()).is_ok() {
                let _ = file.flush();
                self.written_bytes = self.written_bytes.saturating_add(row.len() as u64);
            }
        }
    }

    fn rotate_if_over_limit(&mut self) {
        let disk_too_big = fs::metadata(&self.path)
            .map(|m| m.len() > self.max_bytes)
            .unwrap_or(false);
        if self.written_bytes > self.max_bytes || disk_too_big {
            self.rotate_now();
        }
    }

    fn rotate_now(&mut self) {
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }
        let _ = rotate_file(&self.path);
        match OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(mut file) => {
                if file.write_all(MEMORY_CSV_HEADER.as_bytes()).is_ok() {
                    let _ = file.flush();
                    self.written_bytes = MEMORY_CSV_HEADER.len() as u64;
                } else {
                    self.written_bytes = 0;
                }
                self.file = Some(file);
            }
            Err(_) => {
                self.written_bytes = 0;
            }
        }
    }
}

fn bytes_to_mb_f32(bytes: u64) -> f32 {
    (bytes as f64 / BYTES_PER_MIB_F64) as f32
}

fn engine_state_str(state: EngineState) -> &'static str {
    match state {
        EngineState::Stopped => "stopped",
        EngineState::Starting => "starting",
        EngineState::Running => "running",
        EngineState::Restarting => "restarting",
        EngineState::Failed => "failed",
    }
}

fn format_csv_row(snap: &TelemetrySnapshot) -> String {
    let ts_ms = if snap.timestamp_ms > 0 {
        snap.timestamp_ms
    } else {
        unix_millis()
    };
    format!(
        "{},{},{},{},{:.2},{:.2},{:.2},{:.2},{:.1},{},{}\n",
        ts_ms,
        snap.uptime_secs,
        engine_state_str(snap.state),
        snap.pid.unwrap_or(0),
        snap.memory.private_bytes as f64 / BYTES_PER_MIB_F64,
        snap.memory.working_set_bytes as f64 / BYTES_PER_MIB_F64,
        snap.memory.peak_private_bytes as f64 / BYTES_PER_MIB_F64,
        snap.memory.peak_working_set_bytes as f64 / BYTES_PER_MIB_F64,
        snap.fps,
        snap.cache_hits,
        snap.cache_misses,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aoqi_protocol::MemorySample;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aoqi_telemetry_hist_{tag}_{}_{}",
            std::process::id(),
            unix_millis()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn make_snap(idx: u64, private_mb: u64, ws_mb: u64, fps: f32) -> TelemetrySnapshot {
        TelemetrySnapshot {
            timestamp_ms: 1_750_000_000_000 + idx * 1000,
            state: EngineState::Running,
            pid: Some(4321),
            memory: MemorySample {
                private_bytes: private_mb * BYTES_PER_MIB_U64,
                working_set_bytes: ws_mb * BYTES_PER_MIB_U64,
                peak_private_bytes: (private_mb + 16) * BYTES_PER_MIB_U64,
                peak_working_set_bytes: (ws_mb + 16) * BYTES_PER_MIB_U64,
            },
            uptime_secs: idx,
            fps,
            target_fps: 60,
            cache_hits: idx * 10,
            cache_misses: idx,
            ..TelemetrySnapshot::default()
        }
    }

    #[test]
    fn ring_buffer_caps_at_180_and_extracts_series() {
        let hist = TelemetryHistory::new();
        assert!(hist.is_empty());
        assert_eq!(hist.latest().state, EngineState::Stopped);

        for i in 0..210u64 {
            hist.push(make_snap(i, 100 + i, 150 + i, (i % 60) as f32 + 0.5));
        }

        assert_eq!(hist.len(), TELEMETRY_HISTORY_CAP);
        let all = hist.history();
        assert_eq!(all.len(), 180);
        // Oldest retained is index 30 (210 - 180)
        assert_eq!(all[0].uptime_secs, 30);
        assert_eq!(hist.latest().uptime_secs, 209);

        let ram = hist.ram_mb_series();
        let ws = hist.working_set_mb_series();
        let fps = hist.fps_series();
        assert_eq!(ram.len(), 180);
        assert_eq!(ws.len(), 180);
        assert_eq!(fps.len(), 180);
        assert!((ram[0] - 130.0).abs() < 1e-4);
        assert!((ram[179] - 309.0).abs() < 1e-4);
        assert!((ws[0] - 180.0).abs() < 1e-4);
        assert!((ws[179] - 359.0).abs() < 1e-4);
        assert!((fps[0] - 30.5).abs() < 1e-4);
        assert!((fps[179] - 29.5).abs() < 1e-4);
    }

    #[test]
    fn push_redacts_sensitive_telemetry_messages() {
        let hist = TelemetryHistory::new();
        let mut snap = make_snap(1, 200, 250, 60.0);
        snap.last_message = "auth cookie=secret_ck".to_owned();
        snap.last_error = Some("Authorization: Bearer leaked_jwt".to_owned());
        hist.push(snap);

        let latest = hist.latest();
        assert_eq!(latest.last_message, "auth cookie=<redacted>");
        assert_eq!(
            latest.last_error.as_deref(),
            Some("Authorization: Bearer <redacted>")
        );
    }

    #[test]
    fn csv_logger_writes_header_and_rows() {
        let dir = temp_test_dir("csv_write");
        let hist = TelemetryHistory::new();
        hist.enable_csv(&dir, 1).expect("enable csv");

        hist.push(make_snap(1, 256, 300, 59.5));
        hist.push(make_snap(2, 260, 310, 60.0));

        let csv_text = fs::read_to_string(dir.join(MEMORY_CSV_FILE_NAME)).expect("read csv");
        let lines: Vec<&str> = csv_text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], MEMORY_CSV_HEADER.trim_end());
        assert_eq!(
            lines[1],
            "1750000001000,1,running,4321,256.00,300.00,272.00,316.00,59.5,10,1"
        );
        assert_eq!(
            lines[2],
            "1750000002000,2,running,4321,260.00,310.00,276.00,326.00,60.0,20,2"
        );

        hist.disable_csv();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn csv_logger_rotates_and_preserves_header_on_new_file() {
        let dir = temp_test_dir("csv_rotate");
        let hist = TelemetryHistory::new();
        // Small threshold so just a few rows trigger rotation to memory.csv.1.
        hist.enable_csv_with_max_bytes(&dir, 260)
            .expect("enable csv with small cap");

        for i in 1..=8u64 {
            hist.push(make_snap(i, 128 + i, 192 + i, 60.0));
        }

        let current_path = dir.join(MEMORY_CSV_FILE_NAME);
        let backup_path = dir.join("memory.csv.1");
        assert!(current_path.exists());
        assert!(backup_path.exists(), "memory.csv.1 should be created on rotation");

        let current_text = fs::read_to_string(&current_path).unwrap();
        let backup_text = fs::read_to_string(&backup_path).unwrap();
        assert!(current_text.starts_with(MEMORY_CSV_HEADER));
        assert!(backup_text.starts_with(MEMORY_CSV_HEADER));
        assert!(current_text.len() <= 260);
        assert!(backup_text.len() <= 260);
        assert!(current_text.contains(",8,running,4321,"));
        assert!(!current_text.contains(",1,running,4321,"));

        hist.disable_csv();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloned_telemetry_history_shares_state_and_supports_clear() {
        let hist = TelemetryHistory::new();
        let clone = hist.clone();

        clone.push(make_snap(5, 320, 400, 58.0));
        assert_eq!(hist.len(), 1);
        assert_eq!(hist.latest().uptime_secs, 5);
        assert_eq!(hist.ram_mb_series(), vec![320.0]);
        assert_eq!(hist.working_set_mb_series(), vec![400.0]);
        assert_eq!(hist.fps_series(), vec![58.0]);

        hist.clear();
        assert!(clone.is_empty());
        assert_eq!(clone.latest().uptime_secs, 0);
    }
}
