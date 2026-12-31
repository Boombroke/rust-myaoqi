//! User-selected local images are never uploaded or inserted into the SWF.
use super::app::ClientRuntime;
use anyhow::{ensure, Result};
use egui::{ColorImage, TextureHandle, TextureOptions};
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn load(ctx: &egui::Context, name: &str, raw: &str) -> Result<Option<TextureHandle>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let path = Path::new(raw);
    ensure!(
        path.is_absolute() && !raw.starts_with(['\\', '/']),
        "请选择本机图片"
    );
    let reader = std::fs::File::open(path)?;
    let info = reader.metadata()?;
    ensure!(
        info.is_file() && info.len() <= 16 * 1024 * 1024,
        "图片不能超过 16 MB"
    );
    let mut reader =
        image::ImageReader::new(std::io::BufReader::new(reader)).with_guessed_format()?;
    ensure!(
        matches!(
            reader.format(),
            Some(image::ImageFormat::Jpeg | image::ImageFormat::Png)
        ),
        "只支持 PNG 和 JPEG"
    );
    let mut limits = image::Limits::default();
    limits.max_image_height = Some(8192);
    limits.max_image_width = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode()?.thumbnail(1440, 900).to_rgba8();
    let pixels =
        ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], &img);
    Ok(Some(ctx.load_texture(name, pixels, TextureOptions::LINEAR)))
}

impl ClientRuntime {
    /// Read only the cached loader artwork. Do not execute any movie tags or
    /// make extra requests on the login path.
    pub(super) fn load_login_backdrop(&self) -> Option<TextureHandle> {
        use ruffle_core::swf::{decompress_swf, parse_swf, Tag};
        let bytes = self.cache.login_backdrop()?;
        if bytes.len() > 4_000_000
            || u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) > 8_000_000
        {
            return None;
        }
        let raw = decompress_swf(bytes.as_slice()).ok()?;
        let movie = parse_swf(&raw).ok()?;
        let jpeg = movie.tags.iter().find_map(|tag| match tag {
            Tag::DefineBitsJpeg2 { id: 1, jpeg_data } => Some(*jpeg_data),
            _ => None,
        })?;
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(jpeg), image::ImageFormat::Jpeg);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(3840);
        limits.max_image_height = Some(2240);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        let img = reader.decode().ok()?.to_rgba8();
        if (img.width() as f32 / img.height() as f32 - 12.0 / 7.0).abs() > 0.06 {
            return None;
        }
        let pixels =
            ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], &img);
        Some(self.egui_winit.egui_ctx().load_texture(
            "游戏登录背景",
            pixels,
            TextureOptions::LINEAR,
        ))
    }

    pub(super) fn show_battle_card(&mut self, title: String, preview: bool) -> Option<Instant> {
        let ctx = self.egui_winit.egui_ctx();
        let game = &self.settings.game;
        let mut textures = [None, None];
        for (slot, (name, path)) in textures.iter_mut().zip([
            ("名片背景", game.background_path.clone()),
            ("战前海报", game.poster_path.clone()),
        ]) {
            match load(ctx, name, &path) {
                Ok(tex) => *slot = tex,
                Err(e) => {
                    self.show_toast(format!("{name}加载失败：{e}"));
                    return None;
                }
            }
        }
        self.card_images = textures;
        let ids = self
            .card_images
            .each_ref()
            .map(|v| v.as_ref().map(|t| (t.id(), t.resolution_vec2())));
        let end = Instant::now() + Duration::from_secs(if preview { 8 } else { 2 });
        self.ui_app.state.battle_card = Some((end, ids, title));
        self.ui_dirty = true;
        self.window.request_redraw();
        Some(end)
    }
}
