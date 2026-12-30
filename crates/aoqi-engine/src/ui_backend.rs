//! Non-blocking Flash UI backend with fast Windows Chinese device font loading
//! (`SimSun`/`宋体`, `Microsoft YaHei`/`微软雅黑`, `SimHei`/`黑体`, `Times New Roman`, `Arial`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use aoqi_telemetry::{LogLevel, Logger};
use fontdb::{Database, FaceInfo, Family, Query, Source, Style, Weight};
use ruffle_core::backend::ui::{
    DialogResultFuture, FileDialogResult, FileFilter, FontDefinition, FullscreenError,
    LanguageIdentifier, MouseCursor, MultiDialogResultFuture, MultiFileDialogResult, UiBackend,
    US_ENGLISH,
};
use ruffle_core::font::{DefaultFont, FontFileData, FontQuery, FontType};
use ruffle_core::Player;
use url::Url;

const CHINESE_FALLBACK_FAMILIES: &[&str] = &[
    "Microsoft YaHei",
    "微软雅黑",
    "SimSun",
    "宋体",
    "SimHei",
    "黑体",
    "Arial",
    "Times New Roman",
];

#[cfg(windows)]
const WINDOWS_CORE_FONT_FILES: &[&str] = &[
    // Single unified CJK font (`msyh.ttc`, already loaded & shared zero-copy with egui!)
    // plus tiny Latin faces — saves 26.8 MB over loading separate simsun.ttc + simhei.ttf.
    "msyh.ttc",
    "arial.ttf",
    "arialbd.ttf",
    "times.ttf",
    "segoeui.ttf",
];

/// Fast, low-memory font database loader prioritizing core Windows Chinese and
/// Latin fonts so Flash TextFields render crisp CJK text without scanning every
/// font installed on slow HDDs.
///
/// Process-wide singleton via `OnceLock` so `aoqi-client` (`egui`) and
/// `AoqiFlashEngine` (Ruffle) share ONE loaded font database instead of duplicating
/// ~75 MB of system CJK `.ttc`/`.ttf` font files in RAM.
pub fn load_chinese_font_database() -> Arc<Database> {
    static SHARED_FONT_DB: std::sync::OnceLock<Arc<Database>> = std::sync::OnceLock::new();
    Arc::clone(SHARED_FONT_DB.get_or_init(|| {
        let mut db = Database::new();

        #[cfg(windows)]
        {
            let windir = std::env::var_os("WINDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            let fonts_dir = windir.join("Fonts");
            for file_name in WINDOWS_CORE_FONT_FILES {
                let path = fonts_dir.join(file_name);
                if path.is_file() {
                    let _ = db.load_font_file(&path);
                }
            }
        }

        if db.is_empty() {
            db.load_system_fonts();
        }

        Arc::new(db)
    }))
}

/// Maps common Flash/Chinese font family names (case-insensitive) to an ordered
/// candidate list of system font families.
pub fn font_aliases_for(lowercase_name: &str) -> &'static [&'static str] {
    match lowercase_name.trim() {
        "宋体" | "新宋体" | "simsun" | "nsimsun" | "songti sc" | "stsong" => {
            &["Microsoft YaHei", "微软雅黑", "SimSun", "宋体", "NSimSun"]
        }
        "微软雅黑" | "microsoft yahei" | "microsoft yahei ui" | "yahei" => &[
            "Microsoft YaHei",
            "微软雅黑",
            "Microsoft YaHei UI",
            "SimHei",
            "SimSun",
        ],
        "黑体" | "simhei" | "heiti sc" | "stheiti" => {
            &["Microsoft YaHei", "微软雅黑", "SimHei", "黑体", "SimSun"]
        }
        "楷体" | "楷体_gb2312" | "kaiti" | "stkaiti" => {
            &["KaiTi", "楷体", "SimSun", "Microsoft YaHei"]
        }
        "仿宋" | "仿宋_gb2312" | "fangsong" | "stfangsong" => {
            &["FangSong", "仿宋", "SimSun", "Microsoft YaHei"]
        }
        "times new roman" | "times" | "serif" | "_serif" => {
            &["Times New Roman", "SimSun", "Microsoft YaHei"]
        }
        "arial" | "helvetica" | "sans-serif" | "_sans" => {
            &["Arial", "Microsoft YaHei", "SimSun", "SimHei"]
        }
        "tahoma" => &["Tahoma", "Microsoft YaHei", "SimSun", "Arial"],
        "verdana" => &["Verdana", "Microsoft YaHei", "SimSun", "Arial"],
        "courier new" | "courier" | "monospace" | "_typewriter" => {
            &["Courier New", "SimSun", "Microsoft YaHei"]
        }
        _ => CHINESE_FALLBACK_FAMILIES,
    }
}

/// Configures Ruffle's `DefaultFont` fallback chains with crisp Windows Chinese
/// and Latin fonts (`Microsoft YaHei`, `SimSun`, `SimHei`, `Arial`, `Times New Roman`).
pub fn configure_default_chinese_fonts(player: &mut Player) {
    player.set_default_font(
        DefaultFont::Sans,
        vec![
            "Microsoft YaHei".into(),
            "SimSun".into(),
            "SimHei".into(),
            "Arial".into(),
        ],
    );
    player.set_default_font(
        DefaultFont::Serif,
        vec![
            "Times New Roman".into(),
            "SimSun".into(),
            "Microsoft YaHei".into(),
        ],
    );
    player.set_default_font(
        DefaultFont::Typewriter,
        vec![
            "Courier New".into(),
            "SimSun".into(),
            "Microsoft YaHei".into(),
        ],
    );
    player.set_default_font(
        DefaultFont::JapaneseGothic,
        vec![
            "Microsoft YaHei".into(),
            "SimHei".into(),
            "SimSun".into(),
            "Arial".into(),
        ],
    );
    player.set_default_font(
        DefaultFont::JapaneseGothicMono,
        vec![
            "SimSun".into(),
            "Microsoft YaHei".into(),
            "Courier New".into(),
        ],
    );
    player.set_default_font(
        DefaultFont::JapaneseMincho,
        vec![
            "SimSun".into(),
            "Microsoft YaHei".into(),
            "Times New Roman".into(),
        ],
    );
}

/// Shared UI state observed by the host window (`aoqi-client`) and engine controller.
#[derive(Clone, Debug)]
pub struct SharedUiState {
    pub cursor: Arc<Mutex<MouseCursor>>,
    pub mouse_visible: Arc<AtomicBool>,
    pub clipboard: Arc<Mutex<String>>,
    pub last_download_error: Arc<Mutex<Option<String>>>,
    /// The GPU target may already exist while the movie has not been fetched yet.
    pub(crate) root_movie_loaded: Arc<AtomicBool>,
}

impl Default for SharedUiState {
    fn default() -> Self {
        Self {
            cursor: Arc::new(Mutex::new(MouseCursor::Arrow)),
            mouse_visible: Arc::new(AtomicBool::new(true)),
            clipboard: Arc::new(Mutex::new(String::new())),
            last_download_error: Arc::new(Mutex::new(None)),
            root_movie_loaded: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl SharedUiState {
    pub fn cursor(&self) -> MouseCursor {
        *self.cursor.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn mouse_visible(&self) -> bool {
        self.mouse_visible.load(Ordering::Relaxed)
    }

    pub fn last_download_error(&self) -> Option<String> {
        self.last_download_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Non-blocking `UiBackend` tailored for Aoqi Legend on Windows.
pub struct AoqiUiBackend {
    font_db: Arc<Database>,
    font_bytes_cache: Arc<Mutex<HashMap<PathBuf, Arc<Vec<u8>>>>>,
    state: SharedUiState,
    logger: Logger,
    language: LanguageIdentifier,
}

impl AoqiUiBackend {
    pub fn new(font_db: Arc<Database>, state: SharedUiState, logger: Logger) -> Self {
        let language = "zh-CN"
            .parse::<LanguageIdentifier>()
            .unwrap_or_else(|_| US_ENGLISH.clone());
        Self {
            font_db,
            font_bytes_cache: Arc::new(Mutex::new(HashMap::new())),
            state,
            logger,
            language,
        }
    }

    fn find_face(&self, family_name: &str, is_bold: bool, is_italic: bool) -> Option<&FaceInfo> {
        let target_lower = family_name.to_lowercase();
        let weight = if is_bold { Weight::BOLD } else { Weight::NORMAL };
        let style = if is_italic {
            Style::Italic
        } else {
            Style::Normal
        };

        let canonical = self.font_db.faces().find_map(|face| {
            face.families
                .iter()
                .find(|(fam, _)| fam.to_lowercase() == target_lower)
                .map(|(fam, _)| fam.clone())
        })?;

        let query = Query {
            families: &[Family::Name(&canonical)],
            weight,
            style,
            ..Default::default()
        };
        let id = self.font_db.query(&query)?;
        self.font_db.face(id)
    }

    fn load_face_definition(
        &self,
        registered_name: String,
        face: &FaceInfo,
    ) -> Option<FontDefinition<'static>> {
        let is_bold = face.weight > Weight::NORMAL;
        let is_italic = face.style != Style::Normal;
        let index = face.index;

        match &face.source {
            Source::File(path) => {
                if let Some(static_slice) = aoqi_protocol::load_shared_static_file(path) {
                    let shared: Arc<dyn AsRef<[u8]>> = Arc::new(static_slice);
                    return Some(FontDefinition::FontFile {
                        name: registered_name,
                        is_bold,
                        is_italic,
                        data: FontFileData::new_shared(shared),
                        index,
                    });
                }
                let bytes = self.load_font_file_cached(path)?;
                let shared: Arc<dyn AsRef<[u8]>> = bytes;
                Some(FontDefinition::FontFile {
                    name: registered_name,
                    is_bold,
                    is_italic,
                    data: FontFileData::new_shared(shared),
                    index,
                })
            }
            Source::Binary(bin) | Source::SharedFile(_, bin) => Some(FontDefinition::FontFile {
                name: registered_name,
                is_bold,
                is_italic,
                data: FontFileData::new_shared(bin.clone()),
                index,
            }),
        }
    }

    fn load_font_file_cached(&self, path: &Path) -> Option<Arc<Vec<u8>>> {
        {
            let cache = self
                .font_bytes_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = cache.get(path) {
                return Some(Arc::clone(existing));
            }
        }

        let bytes = match std::fs::read(path) {
            Ok(b) => Arc::new(b),
            Err(err) => {
                self.logger.log_src(
                    LogLevel::Warn,
                    "ui_backend",
                    format!("failed to read font file {}: {err}", path.display()),
                );
                return None;
            }
        };

        let mut cache = self
            .font_bytes_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.insert(path.to_path_buf(), Arc::clone(&bytes));
        Some(bytes)
    }
}

impl UiBackend for AoqiUiBackend {
    fn mouse_visible(&self) -> bool {
        self.state.mouse_visible.load(Ordering::Relaxed)
    }

    fn set_mouse_visible(&mut self, visible: bool) {
        self.state.mouse_visible.store(visible, Ordering::Relaxed);
    }

    fn set_mouse_cursor(&mut self, cursor: MouseCursor) {
        *self.state.cursor.lock().unwrap_or_else(|e| e.into_inner()) = cursor;
    }

    fn clipboard_content(&mut self) -> String {
        self.state
            .clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_clipboard_content(&mut self, content: String) {
        *self
            .state
            .clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = content;
    }

    fn set_fullscreen(&mut self, _is_full: bool) -> Result<(), FullscreenError> {
        Ok(())
    }

    fn display_root_movie_download_failed_message(&self, invalid_swf: bool, fetched_error: String) {
        let msg = if invalid_swf {
            format!("Invalid SWF root movie: {fetched_error}")
        } else {
            format!("Root movie download failed: {fetched_error}")
        };
        *self
            .state
            .last_download_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
        self.logger.log_src(LogLevel::Error, "ui_backend", msg);
    }

    fn message(&self, message: &str) {
        self.logger.log_src(LogLevel::Info, "ui_backend", message);
    }

    fn open_virtual_keyboard(&self) {}

    fn close_virtual_keyboard(&self) {}

    fn language(&self) -> LanguageIdentifier {
        self.language.clone()
    }

    fn display_unsupported_video(&self, url: Url) {
        self.logger.log_src(
            LogLevel::Warn,
            "ui_backend",
            format!("unsupported video stream requested: {url}"),
        );
    }

    fn load_device_font(&self, query: &FontQuery, register: &mut dyn FnMut(FontDefinition)) {
        // 1. Direct case-insensitive family lookup.
        if let Some(face) = self.find_face(&query.name, query.is_bold, query.is_italic) {
            if let Some(def) = self.load_face_definition(query.name.clone(), face) {
                register(def);
                return;
            }
        }

        // 2. Alias & Chinese fallback chain.
        for candidate in font_aliases_for(&query.lowercase_name) {
            if let Some(face) = self.find_face(candidate, query.is_bold, query.is_italic) {
                if let Some(def) = self.load_face_definition(query.name.clone(), face) {
                    register(def);
                    return;
                }
            }
        }
    }

    fn sort_device_fonts(
        &self,
        query: &FontQuery,
        register: &mut dyn FnMut(FontDefinition),
    ) -> Vec<FontQuery> {
        let mut out = Vec::new();
        for &family in &["Microsoft YaHei", "SimSun", "SimHei"] {
            if family.eq_ignore_ascii_case(&query.name) {
                continue;
            }
            if let Some(face) = self.find_face(family, query.is_bold, query.is_italic) {
                if let Some(def) = self.load_face_definition(family.to_owned(), face) {
                    register(def);
                    out.push(FontQuery::new(
                        FontType::Device,
                        family.to_owned(),
                        query.is_bold,
                        query.is_italic,
                    ));
                }
            }
        }
        out
    }

    fn display_file_open_dialog(&mut self, _filters: Vec<FileFilter>) -> Option<DialogResultFuture> {
        Some(Box::pin(async { Ok(FileDialogResult::Canceled) }))
    }

    fn display_file_open_dialog_multiple(
        &mut self,
        _filters: Vec<FileFilter>,
    ) -> Option<MultiDialogResultFuture> {
        Some(Box::pin(async { Ok(MultiFileDialogResult::Canceled) }))
    }

    fn display_file_save_dialog(
        &mut self,
        _file_name: String,
        _title: String,
    ) -> Option<DialogResultFuture> {
        Some(Box::pin(async { Ok(FileDialogResult::Canceled) }))
    }

    fn close_file_dialog(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_backend_tracks_cursor_clipboard_language_and_nonblocking_dialogs() {
        let db = load_chinese_font_database();
        let state = SharedUiState::default();
        let logger = Logger::in_memory();
        let mut ui = AoqiUiBackend::new(db, state.clone(), logger.clone());

        assert_eq!(ui.language().to_string(), "zh-CN");
        assert!(ui.mouse_visible());
        assert_eq!(state.cursor(), MouseCursor::Arrow);

        ui.set_mouse_cursor(MouseCursor::Hand);
        ui.set_mouse_visible(false);
        assert_eq!(state.cursor(), MouseCursor::Hand);
        assert!(!state.mouse_visible());

        ui.set_clipboard_content("奥奇传说".to_owned());
        assert_eq!(ui.clipboard_content(), "奥奇传说");

        ui.display_root_movie_download_failed_message(false, "timeout".to_owned());
        assert!(state
            .last_download_error()
            .as_deref()
            .is_some_and(|s| s.contains("timeout")));

        let dlg = ui.display_file_open_dialog(Vec::new()).unwrap();
        let res = futures::executor::block_on(dlg).unwrap();
        assert!(matches!(res, FileDialogResult::Canceled));
    }

    #[test]
    fn font_alias_resolution_and_windows_chinese_fonts_load() {
        assert!(font_aliases_for("宋体").contains(&"SimSun"));
        assert!(font_aliases_for("微软雅黑").contains(&"Microsoft YaHei"));
        assert!(font_aliases_for("黑体").contains(&"SimHei"));

        let db = load_chinese_font_database();
        let state = SharedUiState::default();
        let logger = Logger::in_memory();
        let ui = AoqiUiBackend::new(Arc::clone(&db), state, logger);

        if !db.is_empty() {
            let mut registered = 0usize;
            let q = FontQuery::new(FontType::Device, "宋体".to_owned(), false, false);
            ui.load_device_font(&q, &mut |_def| {
                registered += 1;
            });
            assert!(
                registered >= 1,
                "expected at least one device font loaded for 宋体 when system fonts exist"
            );
        }
    }
}
