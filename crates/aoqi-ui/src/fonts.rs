//! Zero-tofu Windows CJK typography loader for `egui 0.38.1`.
//!
//! Searches `fontdb::Database` for crisp Chinese system fonts (`Microsoft YaHei UI`,
//! `Microsoft YaHei`, `Noto Sans CJK SC`, `Source Han Sans SC`, `SimHei`, `SimSun`)
//! and falls back to direct Windows `C:\Windows\Fonts\*` paths so Chinese text
//! renders sharply even when `fontdb` is empty or running in minimal environments.

use std::collections::HashSet;
use std::path::Path;

use egui::{Context, FontData, FontDefinitions, FontFamily};
use fontdb::{Database, Family, Query, Source};

/// Summary of font installation results returned by [`install_cjk_fonts`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FontInstallReport {
    /// Names of fonts successfully registered into `egui::FontDefinitions`.
    pub loaded_fonts: Vec<String>,
    /// `true` when at least one CJK font was loaded for crisp Chinese rendering.
    pub primary_cjk_loaded: bool,
}

struct LoadedFont {
    id: String,
    data: FontData,
    is_cjk: bool,
}

/// Ordered system font family queries searched in `fontdb::Database`.
const CJK_FAMILIES: &[&str] = &[
    "Microsoft YaHei UI",
    "Microsoft YaHei",
    "Noto Sans CJK SC",
    "Source Han Sans SC",
    "PingFang SC",
    "WenQuanYi Micro Hei",
    "SimHei",
    "SimSun",
];

/// Direct Windows system font fallback paths checked when `fontdb` does not
/// contain a matching CJK font (or when `fontdb` was not populated).
const WINDOWS_CJK_FALLBACK_PATHS: &[(&str, &str, u32)] = &[
    ("win_msyh_ui", r"C:\Windows\Fonts\msyh.ttc", 1),
    ("win_msyh", r"C:\Windows\Fonts\msyh.ttc", 0),
    ("win_msyh_ttf", r"C:\Windows\Fonts\msyh.ttf", 0),
    ("win_msyhl", r"C:\Windows\Fonts\msyhl.ttc", 0),
    ("win_simhei", r"C:\Windows\Fonts\simhei.ttf", 0),
    ("win_simsun", r"C:\Windows\Fonts\simsun.ttc", 0),
];

/// Secondary Latin/geometric symbol fallback paths for crisp glyphs on Windows.
const WINDOWS_LATIN_FALLBACK_PATHS: &[(&str, &str, u32)] = &[
    ("win_segoe_ui", r"C:\Windows\Fonts\segoeui.ttf", 0),
    ("win_segoe_sym", r"C:\Windows\Fonts\seguisym.ttf", 0),
];

/// Build `egui::FontDefinitions` with Windows CJK primary typography and
/// monospace Chinese fallback.
pub fn build_cjk_font_definitions(font_db: &Database) -> (FontDefinitions, FontInstallReport) {
    let mut defs = FontDefinitions::default();
    let mut report = FontInstallReport::default();
    let mut seen_ids = HashSet::new();
    let mut loaded_cjk: Vec<LoadedFont> = Vec::new();
    let mut loaded_latin: Vec<LoadedFont> = Vec::new();

    // 1. Try fontdb queries for ONE crisp primary CJK face (avoids loading 19 MB
    //    `msyh.ttc` twice under both "Microsoft YaHei UI" and "Microsoft YaHei").
    for family_name in CJK_FAMILIES {
        if !loaded_cjk.is_empty() {
            break;
        }
        if let Some(font) = load_from_fontdb(font_db, family_name, true) {
            if seen_ids.insert(font.id.clone()) {
                loaded_cjk.push(font);
            }
        }
    }

    // 2. Fallback to direct Windows font files if fontdb did not yield a CJK font.
    if loaded_cjk.is_empty() {
        for &(id, path, index) in WINDOWS_CJK_FALLBACK_PATHS {
            if let Some(font) = load_from_path(id, Path::new(path), index, true) {
                if seen_ids.insert(font.id.clone()) {
                    loaded_cjk.push(font);
                    break;
                }
            }
        }
    }

    // 3. Optional secondary symbol / Segoe UI fallback for crisp geometric symbols.
    if let Some(font) = load_from_fontdb(font_db, "Segoe UI Symbol", false)
        .or_else(|| load_from_fontdb(font_db, "Segoe UI", false))
    {
        if seen_ids.insert(font.id.clone()) {
            loaded_latin.push(font);
        }
    } else {
        for &(id, path, index) in WINDOWS_LATIN_FALLBACK_PATHS {
            if let Some(font) = load_from_path(id, Path::new(path), index, false) {
                if seen_ids.insert(font.id.clone()) {
                    loaded_latin.push(font);
                    break;
                }
            }
        }
    }

    // Register primary CJK fonts at the front of Proportional so Chinese & Latin
    // share unified baseline metrics, and append to Monospace so logs/packets
    // never show tofu squares while keeping ASCII/JSON tabular alignment.
    let mut insert_pos = 0usize;
    for font in loaded_cjk {
        report.primary_cjk_loaded |= font.is_cjk;
        report.loaded_fonts.push(font.id.clone());
        defs.font_data.insert(font.id.clone(), font.data.into());

        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(insert_pos, font.id.clone());
        insert_pos += 1;

        defs.families
            .entry(FontFamily::Monospace)
            .or_default()
            .push(font.id);
    }

    // Append secondary Latin/symbol fallback after primary CJK + default egui fonts.
    for font in loaded_latin {
        report.loaded_fonts.push(font.id.clone());
        defs.font_data.insert(font.id.clone(), font.data.into());

        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .push(font.id.clone());
        defs.families
            .entry(FontFamily::Monospace)
            .or_default()
            .push(font.id);
    }

    (defs, report)
}

/// Install crisp Windows CJK fonts into the given `egui::Context`.
///
/// Safe to call once at startup; gracefully degrades to egui's built-in fonts
/// on headless environments where no system CJK fonts exist.
pub fn install_cjk_fonts(ctx: &Context, font_db: &Database) -> FontInstallReport {
    let (defs, report) = build_cjk_font_definitions(font_db);
    ctx.set_fonts(defs);
    report
}

fn load_from_fontdb(font_db: &Database, family_name: &str, is_cjk: bool) -> Option<LoadedFont> {
    let families = [Family::Name(family_name)];
    let query = Query {
        families: &families,
        ..Query::default()
    };
    let face_id = font_db.query(&query)?;
    let face = font_db.face(face_id)?;
    let index = face.index;
    let id = if face.post_script_name.trim().is_empty() {
        format!("db_{family_name}_{index}")
    } else {
        format!("db_{}_{index}", face.post_script_name)
    };

    let mut data = match &face.source {
        Source::File(path) | Source::SharedFile(path, _) => {
            let static_bytes = aoqi_protocol::load_shared_static_file(path)?;
            FontData::from_static(static_bytes)
        }
        Source::Binary(bin) => {
            let bytes = bin.as_ref().as_ref().to_vec();
            if bytes.is_empty() {
                return None;
            }
            FontData::from_owned(bytes)
        }
    };
    data.index = index;
    Some(LoadedFont { id, data, is_cjk })
}

fn load_from_path(id: &str, path: &Path, index: u32, is_cjk: bool) -> Option<LoadedFont> {
    if !path.is_file() {
        return None;
    }
    let static_bytes = aoqi_protocol::load_shared_static_file(path)?;
    let mut data = FontData::from_static(static_bytes);
    data.index = index;
    Some(LoadedFont {
        id: id.to_owned(),
        data,
        is_cjk,
    })
}
