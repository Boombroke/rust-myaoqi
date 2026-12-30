//! ExternalInterface, FSCommand, and AVM trace adapters bridging `ruffle_core`
//! to `aoqi_compat::AoqiHostBridge` and `aoqi_telemetry::Logger`.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, OnceLock};

use aoqi_compat::{AoqiHostBridge, HostValue};
use aoqi_telemetry::{LogLevel, Logger};
use ruffle_core::backend::log::LogBackend;
use ruffle_core::context::UpdateContext;
use ruffle_core::external::{ExternalInterfaceProvider, FsCommandProvider, Value as ExternalValue};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

/// Official Flash object DOM element ID in Aoqi Legend's `play.html`.
pub const AOQI_FLASH_OBJECT_ID: &str = "myFlash";

/// Losslessly converts a `ruffle_core::external::Value` into an `aoqi_compat::HostValue`.
pub fn external_to_host(value: &ExternalValue) -> HostValue {
    match value {
        ExternalValue::Undefined => HostValue::Undefined,
        ExternalValue::Null => HostValue::Null,
        ExternalValue::Bool(b) => HostValue::Bool(*b),
        ExternalValue::Number(n) => HostValue::Number(*n),
        ExternalValue::String(s) => HostValue::String(s.clone()),
        ExternalValue::List(items) => HostValue::List(items.iter().map(external_to_host).collect()),
        ExternalValue::Object(map) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                out.insert(k.clone(), external_to_host(v));
            }
            HostValue::Object(out)
        }
    }
}

/// Losslessly converts an `aoqi_compat::HostValue` into a `ruffle_core::external::Value`.
pub fn host_to_external(value: &HostValue) -> ExternalValue {
    match value {
        HostValue::Undefined => ExternalValue::Undefined,
        HostValue::Null => ExternalValue::Null,
        HostValue::Bool(b) => ExternalValue::Bool(*b),
        HostValue::Number(n) => ExternalValue::Number(*n),
        HostValue::String(s) => ExternalValue::String(s.clone()),
        HostValue::List(items) => ExternalValue::List(items.iter().map(host_to_external).collect()),
        HostValue::Object(map) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                out.insert(k.clone(), host_to_external(v));
            }
            ExternalValue::Object(out)
        }
    }
}

/// Bridges Ruffle's `ExternalInterface` calls to [`AoqiHostBridge`] while
/// tracking every ActionScript callback registered via `ExternalInterface.addCallback`.
pub struct AoqiExternalInterfaceProvider {
    bridge: AoqiHostBridge,
    logger: Logger,
    registered_callbacks: Arc<Mutex<HashSet<String>>>,
}

impl AoqiExternalInterfaceProvider {
    pub fn new(
        bridge: AoqiHostBridge,
        logger: Logger,
        registered_callbacks: Arc<Mutex<HashSet<String>>>,
    ) -> Self {
        Self {
            bridge,
            logger,
            registered_callbacks,
        }
    }

    pub fn registered_callbacks(&self) -> Arc<Mutex<HashSet<String>>> {
        Arc::clone(&self.registered_callbacks)
    }

    pub fn has_callback(&self, name: &str) -> bool {
        self.registered_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(name)
    }

    pub fn snapshot_callbacks(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .registered_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect();
        names.sort();
        names
    }
}

impl ExternalInterfaceProvider for AoqiExternalInterfaceProvider {
    fn call_method(
        &self,
        _context: &mut UpdateContext<'_>,
        name: &str,
        args: &[ExternalValue],
    ) -> ExternalValue {
        let host_args: Vec<HostValue> = args.iter().map(external_to_host).collect();
        let host_result = self.bridge.call(name, &host_args);
        host_to_external(&host_result)
    }

    fn on_callback_available(&self, name: &str) {
        {
            let mut set = self
                .registered_callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            set.insert(name.to_owned());
        }
        self.logger.log_src(
            LogLevel::Info,
            "external_interface",
            format!("ActionScript callback registered: {name}"),
        );
    }

    fn get_id(&self) -> Option<String> {
        Some(AOQI_FLASH_OBJECT_ID.to_owned())
    }
}

/// Logs Flash `fscommand` invocations cleanly without invoking host shell commands.
pub struct AoqiFsCommandProvider {
    logger: Logger,
}

impl AoqiFsCommandProvider {
    pub fn new(logger: Logger) -> Self {
        Self { logger }
    }
}

impl FsCommandProvider for AoqiFsCommandProvider {
    fn on_fs_command(&self, command: &str, args: &str) -> bool {
        self.logger.log_src(
            LogLevel::Debug,
            "fscommand",
            format!("fscommand({command:?}, {args:?})"),
        );
        false
    }
}

/// Routes AVM1/AVM2 `trace()` output and warnings into `aoqi_telemetry::Logger`.
pub struct AoqiLogBackend {
    logger: Logger,
}

impl AoqiLogBackend {
    pub fn new(logger: Logger) -> Self {
        Self { logger }
    }
}

impl LogBackend for AoqiLogBackend {
    fn avm_trace(&self, message: &str) {
        self.logger.log_src(LogLevel::Debug, "avm_trace", message);
    }

    fn avm_warning(&self, message: &str) {
        self.logger.log_src(LogLevel::Warn, "avm_warning", message);
    }
}

static ACTIVE_TRACING_LOGGER: OnceLock<Mutex<Option<Logger>>> = OnceLock::new();

struct RuffleTracingSubscriber;

struct FieldCollector {
    message: String,
}

impl Visit for FieldCollector {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if !self.message.is_empty() {
            self.message.push_str(" | ");
        }
        if field.name() == "message" {
            let _ = write!(&mut self.message, "{value:?}");
        } else {
            let _ = write!(&mut self.message, "{}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if !self.message.is_empty() {
            self.message.push_str(" | ");
        }
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(&mut self.message, "{}={value}", field.name());
        }
    }
}

impl Subscriber for RuffleTracingSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let level = *metadata.level();
        if level > Level::WARN {
            return false;
        }
        let target = metadata.target();
        target.starts_with("ruffle_") || target.starts_with("avm")
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}
    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let meta = event.metadata();
        if !self.enabled(meta) {
            return;
        }
        let logger = ACTIVE_TRACING_LOGGER
            .get()
            .and_then(|slot| slot.lock().ok())
            .and_then(|guard| guard.clone());
        let Some(logger) = logger else {
            return;
        };
        let mut collector = FieldCollector {
            message: String::new(),
        };
        event.record(&mut collector);
        let level = if *meta.level() == Level::ERROR {
            LogLevel::Error
        } else {
            LogLevel::Warn
        };
        logger.log_src(
            level,
            "ruffle",
            format!("[{}] {}", meta.target(), collector.message),
        );
    }

    fn enter(&self, _span: &Id) {}
    fn exit(&self, _span: &Id) {}
}

/// Installs (idempotently) a lightweight global `tracing` subscriber that routes
/// `ruffle_*` WARN/ERROR diagnostics directly into `aoqi_telemetry::Logger`.
pub fn install_ruffle_tracing_bridge(logger: Logger) {
    let slot = ACTIVE_TRACING_LOGGER.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(logger);
    }
    let _ = tracing::subscriber::set_global_default(RuffleTracingSubscriber);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_external_value_round_trip_is_lossless() {
        let mut nested_obj = BTreeMap::new();
        nested_obj.insert("undef".to_owned(), HostValue::Undefined);
        nested_obj.insert("nil".to_owned(), HostValue::Null);
        nested_obj.insert("flag".to_owned(), HostValue::Bool(true));
        nested_obj.insert("num".to_owned(), HostValue::Number(42.5));
        nested_obj.insert("text".to_owned(), HostValue::String("奥奇传说".to_owned()));
        nested_obj.insert(
            "arr".to_owned(),
            HostValue::List(vec![
                HostValue::Number(1.0),
                HostValue::Bool(false),
                HostValue::String("item".to_owned()),
            ]),
        );

        let original = HostValue::Object(nested_obj);
        let ext = host_to_external(&original);
        let round_tripped = external_to_host(&ext);
        assert_eq!(original, round_tripped);

        // Also test ExternalValue -> HostValue -> ExternalValue directly.
        let ext_list = ExternalValue::List(vec![
            ExternalValue::Undefined,
            ExternalValue::Null,
            ExternalValue::Bool(false),
            ExternalValue::Number(-123.75),
            ExternalValue::String("QQLogin#sid".to_owned()),
        ]);
        let host = external_to_host(&ext_list);
        assert_eq!(host_to_external(&host), ext_list);
    }

    #[test]
    fn external_provider_tracks_callbacks_and_returns_myflash_id() {
        let dir = std::env::temp_dir().join(format!(
            "aoqi_engine_ext_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = aoqi_cache::AssetCache::open(dir.clone(), 4 * 1024 * 1024).unwrap();
        let logger = Logger::in_memory();
        let bridge = AoqiHostBridge::new(cache, logger.clone());
        let callbacks = Arc::new(Mutex::new(HashSet::new()));

        let provider = AoqiExternalInterfaceProvider::new(bridge, logger.clone(), callbacks);
        assert_eq!(provider.get_id().as_deref(), Some("myFlash"));

        provider.on_callback_available("indexedDBInitFinallyCallback");
        provider.on_callback_available("indexedDBLoadCallback");
        provider.on_callback_available("callASFromJS");

        assert!(provider.has_callback("indexedDBInitFinallyCallback"));
        assert!(provider.has_callback("indexedDBLoadCallback"));
        assert!(provider.has_callback("callASFromJS"));
        assert!(!provider.has_callback("unknownCallback"));
        assert_eq!(
            provider.snapshot_callbacks(),
            vec![
                "callASFromJS".to_owned(),
                "indexedDBInitFinallyCallback".to_owned(),
                "indexedDBLoadCallback".to_owned(),
            ]
        );
        assert!(logger
            .recent()
            .iter()
            .any(|e| e.source == "external_interface" && e.message.contains("callASFromJS")));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
