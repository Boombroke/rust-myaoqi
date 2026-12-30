use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::backend::audio::SoundHandle;
use crate::binary_data::BinaryData;
use crate::display_object::{
    Avm1Button, Avm2Button, BitmapClass, EditText, Graphic, MorphShape, MovieClip, Text, Video,
};
use crate::font::Font;
use crate::tag_utils::SwfSlice;
use gc_arena::barrier::unlock;
use gc_arena::lock::Lock;
use gc_arena::{Collect, Gc, Mutation};
use ruffle_render::backend::RenderBackend;
use ruffle_render::bitmap::{Bitmap as RenderBitmap, BitmapFormat, BitmapHandle, BitmapSize};
use ruffle_render::error::Error as RenderError;
use swf::DefineBitsLossless;

static TXC_CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();
static TXC_WRITE_TX: OnceLock<std::sync::mpsc::SyncSender<(PathBuf, Vec<u8>)>> = OnceLock::new();

/// Configures the persistent on-disk pre-decoded SWF texture (`.txc`) cache directory.
pub fn set_txc_cache_dir(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let _ = TXC_CACHE_DIR.set(dir);
    let _ = TXC_WRITE_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(PathBuf, Vec<u8>)>(512);
        let _ = std::thread::Builder::new()
            .name("aoqi-txc-writer".to_owned())
            .spawn(move || {
                while let Ok((path, bytes)) = rx.recv() {
                    if path.exists() {
                        continue;
                    }
                    let tmp = path.with_extension("tmp");
                    if std::fs::write(&tmp, &bytes).is_ok() {
                        let _ = std::fs::rename(&tmp, &path);
                    } else {
                        let _ = std::fs::remove_file(&tmp);
                    }
                }
            });
        tx
    });
}

fn hash_txc_parts(tag: u8, meta: u64, parts: &[&[u8]]) -> (u64, u64) {
    let mut h1: u64 = 0xcbf29ce484222325 ^ u64::from(tag);
    let mut h2: u64 = 0x84222325cbf29ce4 ^ meta;
    for part in parts {
        h1 ^= part.len() as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        for chunk in part.chunks(8) {
            let mut v = 0u64;
            for (i, &b) in chunk.iter().enumerate() {
                v |= (b as u64) << (i * 8);
            }
            h1 ^= v;
            h1 = h1.wrapping_mul(0x100000001b3);
            h2 = h2.wrapping_add(v ^ (v >> 33));
            h2 = h2.wrapping_mul(0xff51afd7ed558ccd);
        }
    }
    h1 ^= h1 >> 33;
    h2 ^= h2 >> 33;
    (h1, h2)
}

fn try_load_txc(h1: u64, h2: u64) -> Option<RenderBitmap<'static>> {
    let dir = TXC_CACHE_DIR.get()?;
    let path = dir.join(format!("{h1:016x}{h2:016x}.txc"));
    let raw = std::fs::read(&path).ok()?;
    if raw.len() < 16 || &raw[0..4] != b"TXC1" {
        return None;
    }
    let width = u32::from_le_bytes(raw[4..8].try_into().ok()?);
    let height = u32::from_le_bytes(raw[8..12].try_into().ok()?);
    let fmt = match raw[12] {
        0 => BitmapFormat::Rgb,
        1 => BitmapFormat::Rgba,
        _ => return None,
    };
    let expected = fmt.length_for_size(width as usize, height as usize);
    if raw.len() != 16 + expected {
        return None;
    }
    Some(RenderBitmap::new(
        width,
        height,
        fmt,
        Cow::Owned(raw[16..].to_vec()),
    ))
}

fn queue_save_txc(h1: u64, h2: u64, bitmap: &RenderBitmap<'_>) {
    let fmt_byte = match bitmap.format() {
        BitmapFormat::Rgb => 0u8,
        BitmapFormat::Rgba => 1u8,
        _ => return,
    };
    let data = bitmap.data();
    if data.len() < 32 * 1024 || data.len() > 8 * 1024 * 1024 {
        return;
    }
    let (Some(dir), Some(tx)) = (TXC_CACHE_DIR.get(), TXC_WRITE_TX.get()) else {
        return;
    };
    let path = dir.join(format!("{h1:016x}{h2:016x}.txc"));
    if path.exists() {
        return;
    }
    let mut out = Vec::with_capacity(16 + data.len());
    out.extend_from_slice(b"TXC1");
    out.extend_from_slice(&bitmap.width().to_le_bytes());
    out.extend_from_slice(&bitmap.height().to_le_bytes());
    out.push(fmt_byte);
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(data);
    let _ = tx.try_send((path, out));
}

#[derive(Copy, Clone, Collect, Debug)]
#[collect(no_drop)]
pub enum Character<'gc> {
    EditText(EditText<'gc>),
    Graphic(Graphic<'gc>),
    MovieClip(MovieClip<'gc>),
    Bitmap(Gc<'gc, BitmapCharacter<'gc>>),
    Avm1Button(Avm1Button<'gc>),
    Avm2Button(Avm2Button<'gc>),
    Font(Font<'gc>),
    MorphShape(MorphShape<'gc>),
    Text(Text<'gc>),
    Sound(#[collect(require_static)] SoundHandle),
    Video(Video<'gc>),
    BinaryData(Gc<'gc, BinaryData>),
}

#[derive(Collect, Debug)]
#[collect(no_drop)]
pub struct BitmapCharacter<'gc> {
    #[collect(require_static)]
    compressed: CompressedBitmap,
    /// A lazily constructed GPU handle, used when performing fills with this bitmap.
    /// Evictable under memory pressure and re-decoded transparently from `compressed`.
    #[collect(require_static)]
    handle: RefCell<Option<BitmapHandle>>,
    /// Render frame counter when this bitmap was last drawn/used.
    #[collect(require_static)]
    last_used_frame: Cell<u64>,
    /// The bitmap class set by `SymbolClass` - this is used when we instantaite
    /// a `Bitmap` displayobject.
    avm2_class: Lock<BitmapClass<'gc>>,
}

impl<'gc> BitmapCharacter<'gc> {
    pub fn new(compressed: CompressedBitmap) -> Self {
        Self {
            compressed,
            handle: RefCell::new(None),
            last_used_frame: Cell::new(0),
            avm2_class: Lock::new(BitmapClass::NoSubclass),
        }
    }

    pub fn compressed(&self) -> &CompressedBitmap {
        &self.compressed
    }

    pub fn avm2_class(&self) -> BitmapClass<'gc> {
        self.avm2_class.get()
    }

    pub fn set_avm2_class(this: Gc<'gc, Self>, bitmap_class: BitmapClass<'gc>, mc: &Mutation<'gc>) {
        unlock!(Gc::write(mc, this), Self, avm2_class).set(bitmap_class);
    }

    pub fn bitmap_handle(
        &self,
        backend: &mut dyn RenderBackend,
    ) -> Result<BitmapHandle, RenderError> {
        self.last_used_frame.set(crate::player::current_render_frame());
        if let Some(handle) = self.handle.borrow().as_ref() {
            return Ok(handle.clone());
        }
        let decoded = self.compressed.decode()?;
        let new_handle = backend.register_static_bitmap(decoded)?;
        *self.handle.borrow_mut() = Some(new_handle.clone());
        Ok(new_handle)
    }

    /// Evicts the cached GPU texture handle if this bitmap has not been drawn since `min_frame`.
    pub fn evict_if_idle(&self, min_frame: u64) -> bool {
        if self.last_used_frame.get() < min_frame {
            self.handle.borrow_mut().take().is_some()
        } else {
            false
        }
    }
}

/// Holds a bitmap from an SWF tag, plus the decoded width/height.
/// We avoid decompressing the image until it's actually needed - some pathological SWFS
/// like 'House' have thousands of highly-compressed (mostly empty) bitmaps, which can
/// take over 10GB of ram if we decompress them all during preloading.
#[derive(Clone, Debug)]
pub enum CompressedBitmap {
    Jpeg {
        data: SwfSlice,
        alpha: Option<SwfSlice>,
        // Ideally we'd fetch the jpeg tables from the movie library instead of storing
        // them here, but this wouldn't be very practical.
        jpeg_tables: Option<SwfSlice>,
        width: u32,
        height: u32,
    },
    Lossless(DefineBitsLossless<SwfSlice>),
}

impl CompressedBitmap {
    pub fn from_jpeg(
        data: SwfSlice,
        alpha: Option<SwfSlice>,
        jpeg_tables: Option<SwfSlice>,
    ) -> Result<Self, RenderError> {
        // No need to append JPEG tables here.
        let (width, height) =
            ruffle_render::utils::decode_define_bits_jpeg_dimensions(data.as_ref())?;
        Ok(CompressedBitmap::Jpeg {
            data,
            alpha,
            jpeg_tables,
            width,
            height,
        })
    }

    pub fn size(&self) -> BitmapSize {
        match self {
            CompressedBitmap::Jpeg { width, height, .. } => BitmapSize {
                width: *width,
                height: *height,
            },
            CompressedBitmap::Lossless(define_bits_lossless) => BitmapSize {
                width: define_bits_lossless.width.into(),
                height: define_bits_lossless.height.into(),
            },
        }
    }

    pub fn decode(&self) -> Result<RenderBitmap<'static>, RenderError> {
        let sz = self.size();
        let est_bytes = (sz.width as usize).saturating_mul(sz.height as usize).saturating_mul(4);
        let cache_key = if TXC_CACHE_DIR.get().is_some()
            && est_bytes >= 32 * 1024
            && est_bytes <= 8 * 1024 * 1024
        {
            Some(match self {
                CompressedBitmap::Jpeg {
                    data,
                    alpha,
                    jpeg_tables,
                    width,
                    height,
                } => {
                    let meta = (u64::from(*width) << 32) | u64::from(*height);
                    hash_txc_parts(
                        1,
                        meta,
                        &[
                            data.as_ref(),
                            alpha.as_ref().map(|a| a.as_ref()).unwrap_or(&[]),
                            jpeg_tables.as_ref().map(|t| t.as_ref()).unwrap_or(&[]),
                        ],
                    )
                }
                CompressedBitmap::Lossless(dl) => {
                    let meta = (u64::from(dl.version) << 48)
                        | (u64::from(dl.width) << 16)
                        | u64::from(dl.height);
                    hash_txc_parts(2, meta, &[dl.data.as_ref()])
                }
            })
        } else {
            None
        };

        if let Some((h1, h2)) = cache_key {
            if let Some(hit) = try_load_txc(h1, h2) {
                return Ok(hit);
            }
        }

        let decoded = match self {
            CompressedBitmap::Jpeg {
                data,
                alpha,
                jpeg_tables,
                width: _,
                height: _,
            } => {
                let alpha = alpha.as_ref().map(|a| a.as_ref());
                let jpeg_tables = jpeg_tables.as_ref().map(|t| t.as_ref());
                ruffle_render::utils::decode_define_bits_jpeg(data.as_ref(), alpha, jpeg_tables)
            }
            CompressedBitmap::Lossless(define_bits_lossless) => {
                ruffle_render::utils::decode_define_bits_lossless(define_bits_lossless)
            }
        }?;

        if let Some((h1, h2)) = cache_key {
            queue_save_txc(h1, h2, &decoded);
        }
        Ok(decoded)
    }
}
