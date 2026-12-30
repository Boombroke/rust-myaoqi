//! Structured logging, sensitive-credential redaction, UTC time helpers, and
//! bounded telemetry history / CSV recording for the Aoqi Legend suite.

pub mod history;
pub mod logger;
pub mod redact;
mod rotate;
pub mod time;

pub use history::{
    TelemetryHistory, MEMORY_CSV_FILE_NAME, MEMORY_CSV_HEADER, TELEMETRY_HISTORY_CAP,
};
pub use logger::{LogEntry, LogLevel, Logger, LOG_FILE_NAME, RECENT_LOG_CAP};
pub use redact::redact_sensitive;
pub use time::{short_utc_time, unix_millis, utc_timestamp};
