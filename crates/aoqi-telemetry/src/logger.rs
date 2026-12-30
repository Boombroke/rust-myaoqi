use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::redact::redact_sensitive;
use crate::rotate::rotate_if_needed;
use crate::time::utc_timestamp;

/// Maximum number of structured entries kept in the in-memory UI ring buffer.
pub const RECENT_LOG_CAP: usize = 250;

/// Primary on-disk log filename inside `logs_dir`.
pub const LOG_FILE_NAME: &str = "aoqi.log";

const BYTES_PER_MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    /// Parses a level name case-insensitively, defaulting unknown values to `Info`.
    pub fn parse(level: &str) -> Self {
        match level.trim().to_ascii_lowercase().as_str() {
            "debug" | "trace" => Self::Debug,
            "warn" | "warning" => Self::Warn,
            "error" | "err" | "fatal" => Self::Error,
            _ => Self::Info,
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: LogLevel,
    pub source: String,
    pub message: String,
}

impl LogEntry {
    pub fn format_line(&self) -> String {
        if self.source.is_empty() {
            format!("{} [{}] {}", self.timestamp, self.level, self.message)
        } else {
            format!(
                "{} [{}] [{}] {}",
                self.timestamp, self.level, self.source, self.message
            )
        }
    }
}

impl fmt::Display for LogEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_line())
    }
}

/// Thread-safe, cloneable structured logger with automatic secret redaction,
/// bounded in-memory ring buffer (250 entries), and single-backup file rotation.
#[derive(Clone)]
pub struct Logger {
    inner: Arc<Mutex<LoggerInner>>,
}

struct LoggerInner {
    dir: Option<PathBuf>,
    max_bytes: u64,
    recent: VecDeque<LogEntry>,
    file: Option<File>,
}

impl fmt::Debug for Logger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dir = self.logs_dir();
        f.debug_struct("Logger").field("logs_dir", &dir).finish()
    }
}

impl Default for Logger {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl Logger {
    /// Creates a file-backed logger writing to `<logs_dir>/aoqi.log` and rotating
    /// to `aoqi.log.1` whenever `aoqi.log` exceeds `max_mb` MiB (minimum 1 MiB).
    pub fn new(logs_dir: &Path, max_mb: u64) -> io::Result<Self> {
        let max_bytes = max_mb.max(1).saturating_mul(BYTES_PER_MIB);
        Self::with_max_bytes(logs_dir, max_bytes)
    }

    /// Creates a file-backed logger with an explicit byte rotation threshold
    /// (minimum 1 byte).
    pub fn with_max_bytes(logs_dir: &Path, max_bytes: u64) -> io::Result<Self> {
        fs::create_dir_all(logs_dir)?;
        let limit = max_bytes.max(1);
        let log_path = logs_dir.join(LOG_FILE_NAME);
        rotate_if_needed(&log_path, limit)?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(LoggerInner {
                dir: Some(logs_dir.to_path_buf()),
                max_bytes: limit,
                recent: VecDeque::with_capacity(RECENT_LOG_CAP),
                file: Some(file),
            })),
        })
    }

    /// Creates an in-memory logger with no filesystem side effects (ideal for tests).
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Mutex::new(LoggerInner {
                dir: None,
                max_bytes: 0,
                recent: VecDeque::with_capacity(RECENT_LOG_CAP),
                file: None,
            })),
        }
    }

    /// Records a structured log entry with automatic sensitive-data redaction.
    pub fn log_src(&self, level: LogLevel, source: &str, message: impl AsRef<str>) {
        let entry = LogEntry {
            timestamp: utc_timestamp(),
            level,
            source: redact_sensitive(source),
            message: redact_sensitive(message.as_ref()),
        };
        let line = entry.format_line();

        if let Ok(mut inner) = self.inner.lock() {
            if inner.recent.len() >= RECENT_LOG_CAP {
                inner.recent.pop_front();
            }
            inner.recent.push_back(entry);

            if let Some(file) = inner.file.as_mut() {
                let _ = writeln!(file, "{line}");
                let _ = file.flush();
            }
        }
    }

    pub fn debug(&self, message: impl AsRef<str>) {
        self.log_src(LogLevel::Debug, "", message);
    }

    pub fn info(&self, message: impl AsRef<str>) {
        self.log_src(LogLevel::Info, "", message);
    }

    pub fn warn(&self, message: impl AsRef<str>) {
        self.log_src(LogLevel::Warn, "", message);
    }

    pub fn error(&self, message: impl AsRef<str>) {
        self.log_src(LogLevel::Error, "", message);
    }

    pub fn log(&self, level: &str, msg: impl AsRef<str>) {
        self.log_src(LogLevel::parse(level), "", msg);
    }

    /// Returns up to the last 250 structured log entries (oldest to newest).
    pub fn recent(&self) -> Vec<LogEntry> {
        self.inner
            .lock()
            .map(|g| g.recent.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns up to the last 250 formatted log lines (oldest to newest).
    pub fn recent_lines(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|g| g.recent.iter().map(LogEntry::format_line).collect())
            .unwrap_or_default()
    }

    /// Rotates `aoqi.log` -> `aoqi.log.1` when the active log exceeds its size
    /// limit, bounding total on-disk log usage to roughly `2 * max_mb`.
    pub fn maintain(&self) {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let Some(dir) = guard.dir.clone() else {
            return;
        };
        let path = dir.join(LOG_FILE_NAME);
        let limit = guard.max_bytes;
        let too_big = fs::metadata(&path).map(|m| m.len() > limit).unwrap_or(false);
        if too_big {
            if let Some(mut file) = guard.file.take() {
                let _ = file.flush();
            }
            let _ = rotate_if_needed(&path, limit);
            guard.file = OpenOptions::new().create(true).append(true).open(&path).ok();
        }
    }

    /// Returns the configured logs directory, or `None` for in-memory loggers.
    pub fn logs_dir(&self) -> Option<PathBuf> {
        self.inner.lock().ok().and_then(|g| g.dir.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::unix_millis;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aoqi_telemetry_{tag}_{}_{}",
            std::process::id(),
            unix_millis()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn log_level_labels_display_and_parsing() {
        assert_eq!(LogLevel::Debug.label(), "DEBUG");
        assert_eq!(LogLevel::Info.label(), "INFO");
        assert_eq!(LogLevel::Warn.label(), "WARN");
        assert_eq!(LogLevel::Error.label(), "ERROR");
        assert_eq!(format!("{}", LogLevel::Warn), "WARN");
        assert_eq!(LogLevel::parse("debug"), LogLevel::Debug);
        assert_eq!(LogLevel::parse("WARNING"), LogLevel::Warn);
        assert_eq!(LogLevel::parse("err"), LogLevel::Error);
        assert_eq!(LogLevel::parse("unknown"), LogLevel::Info);
    }

    #[test]
    fn in_memory_logger_redacts_and_caps_ring_buffer_at_250() {
        let logger = Logger::in_memory();
        assert_eq!(logger.logs_dir(), None);

        for i in 0..300 {
            logger.log_src(
                LogLevel::Info,
                "ipc",
                format!("msg #{i} token=secret_{i} btst_uuid=uuid_{i}"),
            );
        }

        let entries = logger.recent();
        assert_eq!(entries.len(), RECENT_LOG_CAP);
        assert_eq!(entries[0].source, "ipc");
        assert!(entries[0].message.contains("msg #50"));
        assert!(entries[0].message.contains("token=<redacted>"));
        assert!(entries[0].message.contains("btst_uuid=<redacted>"));
        assert!(!entries[0].message.contains("secret_50"));
        assert!(entries.last().unwrap().message.contains("msg #299"));

        let lines = logger.recent_lines();
        assert_eq!(lines.len(), RECENT_LOG_CAP);
        assert!(lines[0].contains("[INFO] [ipc] msg #50 token=<redacted>"));
    }

    #[test]
    fn logger_convenience_methods_and_disk_redaction() {
        let dir = temp_test_dir("logger_disk");
        let logger = Logger::new(&dir, 1).expect("create file logger");
        assert_eq!(logger.logs_dir(), Some(dir.clone()));

        logger.debug("dbg password=pw1");
        logger.info("inf --cookie sid=abc123");
        logger.warn("wrn Authorization: Bearer jwt_secret");
        logger.error(r#"err {"token":"tok_secret"}"#);
        logger.log("WARN", "custom aq_qq_login_sid=qq999");

        let entries = logger.recent();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].level, LogLevel::Debug);
        assert_eq!(entries[1].level, LogLevel::Info);
        assert_eq!(entries[2].level, LogLevel::Warn);
        assert_eq!(entries[3].level, LogLevel::Error);
        assert_eq!(entries[4].level, LogLevel::Warn);

        let disk = fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("read aoqi.log");
        assert!(!disk.contains("pw1"));
        assert!(!disk.contains("abc123"));
        assert!(!disk.contains("jwt_secret"));
        assert!(!disk.contains("tok_secret"));
        assert!(!disk.contains("qq999"));
        assert!(disk.contains("password=<redacted>"));
        assert!(disk.contains("--cookie <redacted>"));
        assert!(disk.contains("Authorization: Bearer <redacted>"));
        assert!(disk.contains(r#""token":"<redacted>""#));
        assert!(disk.contains("aq_qq_login_sid=<redacted>"));

        drop(logger);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn maintain_rotates_aoqi_log_when_exceeding_limit() {
        let dir = temp_test_dir("logger_rotate");
        let logger = Logger::with_max_bytes(&dir, 256).expect("create logger");

        for i in 0..10 {
            logger.info(format!("rotation payload line number {i:03} padding-xxxxxxxxxxxx"));
        }

        let log_path = dir.join(LOG_FILE_NAME);
        let backup_path = dir.join("aoqi.log.1");
        assert!(fs::metadata(&log_path).unwrap().len() > 256);
        assert!(!backup_path.exists());

        logger.maintain();
        assert!(backup_path.exists(), "aoqi.log.1 should exist after maintain()");
        assert_eq!(fs::metadata(&log_path).unwrap().len(), 0);

        logger.info("fresh line after rotation");
        let fresh = fs::read_to_string(&log_path).unwrap();
        assert!(fresh.contains("fresh line after rotation"));
        assert!(!fresh.contains("rotation payload line number 000"));

        let old = fs::read_to_string(&backup_path).unwrap();
        assert!(old.contains("rotation payload line number 000"));

        drop(logger);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn logger_new_rotates_preexisting_oversized_log() {
        let dir = temp_test_dir("logger_new_rotate");
        let log_path = dir.join(LOG_FILE_NAME);
        // Write >1 MiB directly to trigger rotation on Logger::new(&dir, 1).
        let oversized = vec![b'A'; 1024 * 1024 + 64];
        fs::write(&log_path, &oversized).expect("seed oversized log");

        let logger = Logger::new(&dir, 1).expect("new logger rotates oversized file");
        logger.info("after startup rotation");

        let backup_path = dir.join("aoqi.log.1");
        assert!(backup_path.exists());
        assert_eq!(fs::metadata(&backup_path).unwrap().len(), oversized.len() as u64);
        let current = fs::read_to_string(&log_path).unwrap();
        assert!(current.contains("after startup rotation"));

        drop(logger);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn logger_clone_shares_ring_and_repeated_maintain_bounds_backups() {
        let dir = temp_test_dir("logger_multi_rotate");
        let logger = Logger::with_max_bytes(&dir, 180).expect("create logger");
        let clone = logger.clone();

        for batch in 0..3 {
            for i in 0..6 {
                clone.log_src(
                    LogLevel::Info,
                    "engine",
                    format!("batch={batch} item={i} payload-aaaaaaaaaaaaaa"),
                );
            }
            logger.maintain();
        }

        // Only aoqi.log and aoqi.log.1 should exist (never .2, .3, etc.).
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(entries.contains(&"aoqi.log".to_owned()));
        assert!(entries.contains(&"aoqi.log.1".to_owned()));
        assert_eq!(entries.len(), 2);

        // Cloned handle shares the exact same in-memory ring buffer.
        assert_eq!(logger.recent().len(), 18);
        assert_eq!(clone.recent().len(), 18);

        drop(clone);
        drop(logger);
        let _ = fs::remove_dir_all(&dir);
    }
}
