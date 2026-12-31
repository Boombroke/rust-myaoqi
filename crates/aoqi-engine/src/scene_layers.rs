//! In-memory replacements for the two visual layers used by the original launcher.
//! Only a named sprite's rectangular bitmap is changed. All other raw tags, in
//! particular ABC, SymbolClass, timeline, combat locators and effects, pass through.
use anyhow::{anyhow, ensure, Context, Result};
use aoqi_cache::AssetCache;
use aoqi_telemetry::{LogLevel, Logger};
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader};
use ruffle_core::swf::{self, FillStyle, Fixed16, PlaceObjectAction, Tag};
use std::{collections::HashMap, io::Cursor, path::Path, sync::Arc, time::Duration};
use tokio::{runtime::Handle, sync::OnceCell};

const H5: &str = "https://aoqi.100bt.com/h5/";
const MAX_IMAGE: usize = 16 * 1024 * 1024;
type Posters = HashMap<u32, String>;

#[derive(Clone, Default)]
pub(crate) struct SceneLayers {
    // The official release manifest is immutable during this movie's lifetime.
    posters: Arc<OnceCell<Posters>>,
}

#[derive(Debug, PartialEq)]
enum Layer {
    Poster { face: u32, target: u32 },
    Scene { name: String, path: String },
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 24 && s.bytes().all(|v| v.is_ascii_digit())
}

fn request(cache: &AssetCache, url: &str) -> Option<Layer> {
    let path = url
        .strip_prefix("http://aoqi.100bt.com/play/")
        .or_else(|| url.strip_prefix("https://aoqi.100bt.com/play/"))?;
    let (file, version) = path.strip_suffix(".swf")?.split_once('~')?;
    if !digits(version) {
        return None;
    }
    if let Some(id) = file.strip_prefix("peticon/peticon").filter(|v| digits(v)) {
        let face = id.parse::<u32>().ok().filter(|&v| v > 0)?;
        return Some(Layer::Poster {
            face,
            target: cache.hd_poster_id(face)?,
        });
    }
    let name = match file.strip_prefix("battlebg/") {
        Some(name @ ("default" | "superbaihuround")) => name,
        _ => file
            .strip_prefix("battlebackground/bg_")
            .filter(|id| digits(id))?,
    };
    Some(Layer::Scene {
        name: name.into(),
        path: cache.battle_scene()?,
    })
}

fn decode(data: &[u8]) -> Result<DynamicImage> {
    ensure!(data.len() <= MAX_IMAGE, "图片超过 16 MB");
    let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    ensure!(
        matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg)),
        "请使用 PNG 或 JPEG"
    );
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let (w, h) = ImageReader::new(Cursor::new(data))
        .with_guessed_format()?
        .into_dimensions()?;
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 24_000_000,
        "图片尺寸超限"
    );
    Ok(reader.decode()?)
}

fn scene(path: &Path) -> Result<DynamicImage> {
    use std::io::Read;
    ensure!(
        path.is_absolute() && !path.to_string_lossy().starts_with(['\\', '/']),
        "请选择本机图片"
    );
    let file = std::fs::File::open(path)?;
    let info = file.metadata()?;
    ensure!(
        info.is_file() && info.len() <= MAX_IMAGE as u64,
        "请选择 16 MB 以内的图片"
    );
    let mut bytes = Vec::new();
    file.take((MAX_IMAGE + 1) as u64).read_to_end(&mut bytes)?;
    decode(&bytes)
}

pub fn battle_scene_dimensions(path: &Path) -> Result<(u32, u32)> {
    let dims = scene(path)?.dimensions();
    ensure!(dims.0 >= 12 && dims.1 >= 7, "图片过小");
    Ok(dims)
}

fn scene_bitmap(path: &Path, alpha_size: Option<(u32, u32)>) -> Result<(Vec<u8>, (u32, u32))> {
    let img = scene(path)?;
    // Crop first so a panorama cannot produce a huge intermediate resize.
    let (w, h) = img.dimensions();
    let scale = (w / 12).min(h / 7);
    ensure!(scale > 0, "图片过小");
    let (cw, ch) = (scale * 12, scale * 7);
    let mut crop = img.crop_imm((w - cw) / 2, (h - ch) / 2, cw, ch);
    // JPEG3 stores a separate alpha plane. Preserve its dimensions and bytes.
    if let Some((tw, th)) = alpha_size.or_else(|| (scale > 160).then_some((1920, 1120))) {
        ensure!(tw > 0 && th > 0 && tw <= 4096 && th <= 4096, "背景遮罩超限");
        crop = crop.resize_exact(tw, th, image::imageops::FilterType::Triangle);
    }
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95)
        .encode_image(&crop.to_rgb8())?;
    Ok((bytes, crop.dimensions()))
}

enum Artwork<'a> {
    Scene(&'a Path),
    Poster(&'a [u8]),
}

// Independent of the Flash cookie jar, without referrals, account data or redirects.
async fn download(url: &str, limit: usize) -> Result<Vec<u8>> {
    let mut res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?
        .get(url)
        .send()
        .await?;
    ensure!(res.status().is_success(), "官方资源不可用");
    let mut result = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        ensure!(result.len() + chunk.len() <= limit, "官方资源超过大小限制");
        result.extend_from_slice(&chunk);
    }
    Ok(result)
}

fn poster_entries(map: &serde_json::Value, result: &mut Posters) {
    let Some(map) = map.as_object() else { return };
    for (key, value) in map {
        let Some(id) = key
            .strip_prefix("peticon/background/peticon")
            .and_then(|s| s.strip_suffix(".png"))
            .filter(|s| digits(s))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some(v) = value.as_str().filter(|v| digits(v)) {
            result.insert(id, format!("{H5}peticon/background/peticon{id}~{v}.png"));
        }
    }
}

// The official version map contains patches only. Unchanged artwork lives
// at an unversioned path; a missing key does not mean the artwork is absent.
fn poster_url(table: &Posters, target: u32) -> String {
    table.get(&target).cloned().unwrap_or_else(|| {
        format!("{H5}peticon/background/peticon{target}.png")
    })
}

async fn manifest() -> Result<Posters> {
    let start = format!("{H5}start~{}.json", aoqi_telemetry::unix_millis());
    let first: serde_json::Value = serde_json::from_slice(&download(&start, 2_000_000).await?)?;
    let version = first["version"].as_str().context("H5 版本缺失")?;
    let path = if version.is_empty() {
        format!("{H5}version.json")
    } else {
        ensure!(digits(version), "H5 版本无效");
        format!("{H5}version~{version}.json")
    };
    let table: serde_json::Value = serde_json::from_slice(&download(&path, 4_000_000).await?)?;
    let mut posters = Posters::new();
    poster_entries(&table, &mut posters);
    poster_entries(&first["files"], &mut posters);
    Ok(posters)
}

impl SceneLayers {
    pub(crate) async fn apply(
        &self,
        runtime: &Handle,
        cache: &AssetCache,
        logger: &Logger,
        url: &str,
        original: Vec<u8>,
    ) -> Vec<u8> {
        let Some(layer) = request(cache, url) else {
            return original;
        };
        let (kind, label) = match &layer {
            Layer::Poster { face, target } => ("h5_poster", format!("背包 #{face} → H5 #{target}")),
            Layer::Scene { name, .. } => ("battle_scene", format!("战场 {name}")),
        };
        let this = self.clone();
        let assets = cache.clone();
        let input = Arc::new(original);
        let worker = input.clone();
        let result = runtime
            .spawn(async move {
                match layer {
                    Layer::Scene { name, path } => {
                        tokio::task::spawn_blocking(move || {
                            replace(
                                &worker,
                                &format!("mmo.battle.Background_{name}"),
                                Artwork::Scene(Path::new(&path)),
                            )
                        })
                        .await?
                    }
                    Layer::Poster { face, target } => {
                        let table = this.posters.get_or_try_init(manifest).await?;
                        let key = poster_url(table, target);
                        let reader = assets.clone();
                        let url = key.clone();
                        let cached =
                            tokio::task::spawn_blocking(move || reader.get_bytes(&url)).await?;
                        let fresh = cached.is_none();
                        let png = match cached {
                            Some(v) => v,
                            None => download(&key, MAX_IMAGE).await?,
                        };
                        tokio::task::spawn_blocking(move || {
                            ensure!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "立绘格式错误");
                            let result = replace(
                                &worker,
                                &format!("mmo.pet.peticon{face}_BG"),
                                Artwork::Poster(&png),
                            )?;
                            if fresh {
                                let _ = assets.put_bytes(&key, &png);
                            }
                            Ok(result)
                        })
                        .await?
                    }
                }
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|r| r);
        match result {
            Ok((bytes, (w, h))) => {
                logger.log_src(LogLevel::Info, kind, format!("{label} 已替换 {w}×{h}"));
                bytes
            }
            Err(error) => {
                logger.log_src(LogLevel::Warn, kind, format!("{label} 保留原图 · {error}"));
                Arc::unwrap_or_clone(input)
            }
        }
    }
}

fn replace(swf: &[u8], class: &str, artwork: Artwork<'_>) -> Result<(Vec<u8>, (u32, u32))> {
    let poster = matches!(artwork, Artwork::Poster(_));
    ensure!(
        swf.len() >= 8 && u32::from_le_bytes(swf[4..8].try_into()?) <= 32 * 1024 * 1024,
        "影片过大或不完整"
    );
    let buf = swf::decompress_swf(swf)?;
    let version = buf.header.version();
    let mut reader = swf::read::Reader::new(&buf.data, version);
    let mut tags = Vec::new();
    loop {
        let before = reader.get_ref();
        let tag = reader.read_tag()?;
        let end = tag == Tag::End;
        tags.push((tag, &before[..before.len() - reader.get_ref().len()]));
        if end {
            break;
        }
    }
    let sprite = tags
        .iter()
        .find_map(|(tag, _)| match tag {
            Tag::SymbolClass(links) => links
                .iter()
                .find(|s| s.class_name.as_bytes() == class.as_bytes())
                .map(|s| s.id),
            _ => None,
        })
        .context("没有对应背景类")?;
    let visible = tags
        .iter()
        .find_map(|(tag, _)| match tag {
            Tag::DefineSprite(s) if s.id == sprite => Some(&s.tags),
            _ => None,
        })
        .context("没有对应影片剪辑")?;
    // Some H5 backgrounds are exported from a much wider Flash bitmap.
    // In those movies depth 1 clips depth 2 to a 960x480 viewport. Map the
    // replacement to that viewport, not to the offscreen extent of the bitmap.
    let mut poster_clip = None;
    let mut choices = Vec::new();
    for tag in visible.iter().take_while(|t| **t != Tag::ShowFrame) {
        let Tag::PlaceObject(place) = tag else {
            continue;
        };
        let PlaceObjectAction::Place(shape_id) = place.action else {
            continue;
        };
        let Some(shape) = tags.iter().find_map(|(t, _)| match t {
            Tag::DefineShape(s) if s.id == shape_id => Some(s),
            _ => None,
        }) else {
            continue;
        };
        let w = shape.shape_bounds.width().to_pixels();
        let h = shape.shape_bounds.height().to_pixels();
        let identity = place.matrix.is_none_or(|m| m == swf::Matrix::IDENTITY);
        if poster && place.depth == 1 && identity && place.clip_depth.is_some_and(|d| d >= 2)
            && (w - 960.).abs() < 1. && (h - 480.).abs() < 1.
        {
            poster_clip = Some(shape.shape_bounds);
            continue;
        }
        let clip = poster_clip.filter(|r| place.depth == 2 && identity
            && shape.shape_bounds.x_min <= r.x_min && shape.shape_bounds.x_max >= r.x_max
            && shape.shape_bounds.y_min <= r.y_min && shape.shape_bounds.y_max >= r.y_max);
        let ratio = if poster { 2.0 } else { 12.0 / 7.0 };
        if w < 120.0 || h <= 0.0 || (clip.is_none() && (w / h - ratio).abs() > 0.05) {
            continue;
        }
        for fill in &shape.styles.fill_styles {
            let FillStyle::Bitmap { id, .. } = fill else {
                continue;
            };
            for (bitmap, _) in &tags {
                let size = match bitmap {
                    Tag::DefineBitsJpeg2 { id: source, .. } if source == id => None,
                    Tag::DefineBits { id: source, .. } if clip.is_some() && source == id => None,
                    Tag::DefineBitsJpeg3(data) if clip.is_some() && data.id == *id => None,
                    Tag::DefineBitsJpeg3(data) if !poster && data.id == *id => Some(
                        ruffle_render::utils::decode_define_bits_jpeg_dimensions(data.data)
                            .map_err(|_| anyhow!("背景遮罩尺寸无效"))?,
                    ),
                    _ => continue,
                };
                choices.push((shape_id, *id, size, clip));
            }
        }
    }
    let [(shape_id, bitmap_id, alpha_size, clip)] = choices.as_slice() else {
        return Err(anyhow!("背景图层缺失或不唯一"));
    };
    let local;
    let (image, (w, h)) = match artwork {
        Artwork::Poster(data) => {
            let (w, h) = decode(data)?.dimensions();
            ensure!((w as f64 / h as f64 - 2.0).abs() < 0.05, "立绘宽高比不匹配");
            (data, (w, h))
        }
        Artwork::Scene(path) => {
            let (jpeg, size) = scene_bitmap(path, *alpha_size)?;
            local = jpeg;
            (local.as_slice(), size)
        }
    };
    let mut raw = Vec::new();
    for (mut tag, original) in tags {
        // An H5 PNG carries its own alpha. Keep the Flash mask and all
        // effects above it. Never attach the old JPEG3 alpha to the PNG.
        if poster && matches!(&tag, Tag::DefineBitsJpeg3(b) if b.id == *bitmap_id) {
            swf::write::write_tag(&Tag::DefineBitsJpeg2 { id: *bitmap_id, jpeg_data: image }, version, &mut raw)?;
            continue;
        }
        match &mut tag {
            Tag::DefineBits { id, .. } | Tag::DefineBitsJpeg2 { id, .. } if id == bitmap_id => {
                swf::write::write_tag(
                    &Tag::DefineBitsJpeg2 {
                        id: *id,
                        jpeg_data: image,
                    },
                    version,
                    &mut raw,
                )?;
            }
            Tag::DefineBitsJpeg3(data) if data.id == *bitmap_id => {
                let tag = Tag::DefineBitsJpeg3(swf::DefineBitsJpeg3 {
                    data: image,
                    ..data.clone()
                });
                swf::write::write_tag(&tag, version, &mut raw)?;
            }
            Tag::DefineShape(shape) if shape.id == *shape_id => {
                let bounds = clip.unwrap_or(shape.shape_bounds);
                for fill in &mut shape.styles.fill_styles {
                    if let FillStyle::Bitmap {
                        id,
                        matrix,
                        is_smoothed,
                        ..
                    } = fill
                    {
                        if id != bitmap_id {
                            continue;
                        }
                        ensure!(
                            matrix.b == Fixed16::ZERO && matrix.c == Fixed16::ZERO,
                            "不支持旋转背景"
                        );
                        matrix.a = Fixed16::from_f32(bounds.width().get() as f32 / w as f32);
                        matrix.d = Fixed16::from_f32(bounds.height().get() as f32 / h as f32);
                        matrix.tx = bounds.x_min;
                        matrix.ty = bounds.y_min;
                        *is_smoothed = true;
                    }
                }
                swf::write::write_tag(&tag, version, &mut raw)?;
            }
            _ => raw.extend_from_slice(original),
        }
    }
    let mut header = buf.header.swf_header().clone();
    header.compression = swf::Compression::None;
    let mut movie = Vec::new();
    swf::write::write_swf_raw_tags(&header, &raw, &mut movie)?;
    Ok((movie, (w, h)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_h5_art_uses_the_official_base_path() {
        let mut table = Posters::new();
        let key = "peticon/background/peticon4691.png";
        assert_eq!(poster_url(&table, 4691), format!("{H5}{key}"));
        poster_entries(&serde_json::json!({(key):"123"}), &mut table);
        assert_eq!(poster_url(&table, 4691), format!("{H5}peticon/background/peticon4691~123.png"));
    }

    #[test]
    fn only_numbered_h5_posters_can_enter_the_catalog() {
        let mut posters = Posters::new();
        let data = serde_json::json!({
            "peticon/background/peticon6986.png":"2026010856439815",
            "peticon/background/peticon6986.webp":"1",
            "peticon/background/peticon0.png":"../x",
            "peticon/background/peticon9.png":"3#fragment",
            "peticon/background/peticon+1.png":"9",
            "peticon/fight/peticon2.png":"2",
            "https://untrusted.invalid/peticon/background/peticon9.png":"2"
        });
        poster_entries(&data, &mut posters);
        assert_eq!(posters.len(), 1);
        assert_eq!(
            posters[&6986],
            format!("{H5}peticon/background/peticon6986~2026010856439815.png")
        );
    }

    #[test]
    fn local_scene_rejects_relative_network_and_missing_image_files() {
        for path in [
            "art.png",
            r"\\host\share\art.png",
            "https://aoqi.100bt.com/art.png",
        ] {
            assert!(battle_scene_dimensions(Path::new(path)).is_err());
        }
        assert!(decode(b"not a picture").is_err());
    }
}
