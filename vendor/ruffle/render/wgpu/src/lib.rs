// Remove this when we decide on how to handle multithreaded rendering (especially on wasm)
#![allow(clippy::arc_with_non_send_sync)]

use crate::backend::ActiveFrame;
use crate::bitmaps::BitmapSamplers;
use crate::buffer_pool::{BufferPool, PoolEntry};
use crate::mesh::BitmapBinds;
use crate::pipelines::Pipelines;
use crate::target::{RenderTarget, SwapChainTarget};
use crate::utils::{BufferDimensions, capture_image, format_list, get_backend_names};
use bytemuck::{Pod, Zeroable};
use descriptors::Descriptors;
use ruffle_render::backend::RawTexture;
use ruffle_render::bitmap::{BitmapHandle, BitmapHandleImpl, PixelRegion, SyncHandle};
use ruffle_render::shape_utils::GradientType;
use ruffle_render::tessellator::{Gradient as TessGradient, Vertex as TessVertex};
use std::any::Any;
use std::cell::{Cell, OnceCell};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use swf::GradientSpread;
pub use wgpu;
pub use wgpu_profiler;

pub(crate) static LIVE_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static LIVE_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static LIVE_MESHES: AtomicU64 = AtomicU64::new(0);
pub(crate) static LIVE_MESH_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static LIVE_GRADIENTS: AtomicU64 = AtomicU64::new(0);
pub(crate) static CREATED_EMPTY_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static CAB_POOL_HITS: AtomicU64 = AtomicU64::new(0);
pub(crate) static CAB_POOL_MISSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static CREATED_BITMAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static CREATED_STATIC_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static INLINE_BLENDS: AtomicU64 = AtomicU64::new(0);
pub(crate) static OFFSCREEN_BLENDS: AtomicU64 = AtomicU64::new(0);
pub(crate) static ALPHA_MASKS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_CAB_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_DRAW_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_ENC_FINISH_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_QUEUE_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_POLL_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_FRAMES: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_CHUNKS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_DRAW_CMDS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_DRAWS_TEX: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_DRAWS_COL: AtomicU64 = AtomicU64::new(0);
pub(crate) static SUBMIT_DRAWS_GRD: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn perf_xray_timing_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("AOQI_PERF_XRAY").is_some_and(|v| v != "0"))
}

#[inline]
pub fn record_submit_poll_us(us: u64) {
    SUBMIT_POLL_US.fetch_add(us, Ordering::Relaxed);
}

/// Returns `(cab_us, draw_us, enc_finish_us, queue_submit_us, poll_us, frames, chunks, draws)`.
pub fn take_submit_timing_stats() -> (u64, u64, u64, u64, u64, u64, u64, u64) {
    (
        SUBMIT_CAB_US.swap(0, Ordering::Relaxed),
        SUBMIT_DRAW_US.swap(0, Ordering::Relaxed),
        SUBMIT_ENC_FINISH_US.swap(0, Ordering::Relaxed),
        SUBMIT_QUEUE_US.swap(0, Ordering::Relaxed),
        SUBMIT_POLL_US.swap(0, Ordering::Relaxed),
        SUBMIT_FRAMES.swap(0, Ordering::Relaxed),
        SUBMIT_CHUNKS.swap(0, Ordering::Relaxed),
        SUBMIT_DRAW_CMDS.swap(0, Ordering::Relaxed),
    )
}

pub fn take_draw_kind_stats() -> (u64, u64, u64) {
    (
        SUBMIT_DRAWS_TEX.swap(0, Ordering::Relaxed),
        SUBMIT_DRAWS_COL.swap(0, Ordering::Relaxed),
        SUBMIT_DRAWS_GRD.swap(0, Ordering::Relaxed),
    )
}
pub(crate) static OFFSCREEN_BLEND_BY_MODE: [AtomicU64; 15] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

pub(crate) fn record_offscreen_blend(mode: &ruffle_render::commands::RenderBlendMode) {
    use ruffle_render::commands::RenderBlendMode;
    use swf::BlendMode;
    let idx = match mode {
        RenderBlendMode::Builtin(BlendMode::Normal) => 0,
        RenderBlendMode::Builtin(BlendMode::Layer) => 1,
        RenderBlendMode::Builtin(BlendMode::Multiply) => 2,
        RenderBlendMode::Builtin(BlendMode::Screen) => 3,
        RenderBlendMode::Builtin(BlendMode::Lighten) => 4,
        RenderBlendMode::Builtin(BlendMode::Darken) => 5,
        RenderBlendMode::Builtin(BlendMode::Difference) => 6,
        RenderBlendMode::Builtin(BlendMode::Add) => 7,
        RenderBlendMode::Builtin(BlendMode::Subtract) => 8,
        RenderBlendMode::Builtin(BlendMode::Invert) => 9,
        RenderBlendMode::Builtin(BlendMode::Alpha) => 10,
        RenderBlendMode::Builtin(BlendMode::Erase) => 11,
        RenderBlendMode::Builtin(BlendMode::Overlay) => 12,
        RenderBlendMode::Builtin(BlendMode::HardLight) => 13,
        RenderBlendMode::Shader(_) => 14,
    };
    OFFSCREEN_BLENDS.fetch_add(1, Ordering::Relaxed);
    OFFSCREEN_BLEND_BY_MODE[idx].fetch_add(1, Ordering::Relaxed);
}

pub fn take_blend_stats() -> (u64, u64, u64) {
    (
        INLINE_BLENDS.swap(0, Ordering::Relaxed),
        OFFSCREEN_BLENDS.swap(0, Ordering::Relaxed),
        ALPHA_MASKS.swap(0, Ordering::Relaxed),
    )
}

pub fn take_cab_pool_stats() -> (u64, u64) {
    (
        CAB_POOL_HITS.swap(0, Ordering::Relaxed),
        CAB_POOL_MISSES.swap(0, Ordering::Relaxed),
    )
}

pub fn take_offscreen_blend_breakdown() -> String {
    const NAMES: [&str; 15] = [
        "Norm", "Layer", "Mul", "Scr", "Light", "Dark", "Diff", "Add", "Sub", "Inv", "Alpha",
        "Erase", "Over", "Hard", "Shdr",
    ];
    let mut parts = Vec::new();
    for (i, name) in NAMES.iter().enumerate() {
        let n = OFFSCREEN_BLEND_BY_MODE[i].swap(0, Ordering::Relaxed);
        if n > 0 {
            parts.push(format!("{name}:{n}"));
        }
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(",")
    }
}

pub(crate) fn record_texture_alloc(bytes: u64) {
    LIVE_TEXTURES.fetch_add(1, Ordering::Relaxed);
    LIVE_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn record_mesh_alloc(bytes: u64) {
    LIVE_MESHES.fetch_add(1, Ordering::Relaxed);
    LIVE_MESH_BYTES.fetch_add(bytes, Ordering::Relaxed);
}

type Error = Box<dyn std::error::Error>;

#[macro_use]
pub mod utils;

mod bitmaps;
mod context3d;
mod globals;
mod pipelines;
mod pixel_bender;
pub mod target;

pub mod backend;
mod blend;
mod buffer_builder;
mod buffer_pool;
#[cfg(feature = "clap")]
pub mod clap;
pub mod descriptors;
mod filters;
mod layouts;
mod mesh;
mod shaders;
mod surface;

impl BitmapHandleImpl for Texture {}

pub fn as_texture(handle: &BitmapHandle) -> &Texture {
    <dyn Any>::downcast_ref(&*handle.0).unwrap()
}

pub fn raw_texture_as_texture(handle: &dyn RawTexture) -> &wgpu::Texture {
    <dyn Any>::downcast_ref(handle).unwrap()
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct Transforms {
    world_matrix: [[f32; 4]; 4],
    mult_color: [f32; 4],
    add_color: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct PosVertex {
    position: [f32; 2],
}

impl From<TessVertex> for PosVertex {
    fn from(vertex: TessVertex) -> Self {
        Self {
            position: [vertex.x, vertex.y],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct PosUvVertex {
    position: [f32; 2],
    uv: [f32; 3],
}

impl PosUvVertex {
    pub fn new(x: f32, y: f32, u: f32, v: f32, t: f32) -> Self {
        let position = [x, y];
        let uv = [u, v, t];
        Self { position, uv }
    }

    pub fn from_tessellator(vertex: TessVertex, texture_matrix: &[[f32; 3]; 3]) -> Self {
        let position = [vertex.x, vertex.y];
        let uv = Self::transform_uv(texture_matrix, vertex.x, vertex.y);
        Self { position, uv }
    }

    fn transform_uv(matrix: &[[f32; 3]; 3], x: f32, y: f32) -> [f32; 3] {
        [
            matrix[0][0] * x + matrix[1][0] * y + matrix[2][0],
            matrix[0][1] * x + matrix[1][1] * y + matrix[2][1],
            1.0,
        ]
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct PosColorVertex {
    position: [f32; 2],
    color: [f32; 4],
}

impl From<TessVertex> for PosColorVertex {
    fn from(vertex: TessVertex) -> Self {
        Self {
            position: [vertex.x, vertex.y],
            color: [
                f32::from(vertex.color.r) / 255.0,
                f32::from(vertex.color.g) / 255.0,
                f32::from(vertex.color.b) / 255.0,
                f32::from(vertex.color.a) / 255.0,
            ],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct GradientUniforms {
    focal_point: f32,
    interpolation: i32,
    shape: i32,
    repeat: i32,
}

impl From<TessGradient> for GradientUniforms {
    fn from(gradient: TessGradient) -> Self {
        Self {
            focal_point: gradient.focal_point.to_f32().clamp(-0.98, 0.98),
            interpolation: (gradient.interpolation == swf::GradientInterpolation::LinearRgb) as i32,
            shape: match gradient.gradient_type {
                GradientType::Linear => 1,
                GradientType::Radial => 2,
                GradientType::Focal => 3,
            },
            repeat: match gradient.repeat_mode {
                GradientSpread::Pad => 1,
                GradientSpread::Reflect => 2,
                GradientSpread::Repeat => 3,
            },
        }
    }
}

#[derive(Debug)]
pub enum QueueSyncHandle {
    AlreadyCopied {
        index: Option<wgpu::SubmissionIndex>,
        buffer: PoolEntry<wgpu::Buffer, BufferDimensions>,
        copy_dimensions: BufferDimensions,
        descriptors: Arc<Descriptors>,
    },
    NotCopied {
        handle: BitmapHandle,
        copy_area: PixelRegion,
        descriptors: Arc<Descriptors>,
        pool: Arc<BufferPool<wgpu::Buffer, BufferDimensions>>,
    },
}

impl SyncHandle for QueueSyncHandle {}

impl QueueSyncHandle {
    pub fn capture<R, F: FnOnce(&[u8], u32) -> R>(
        self,
        with_rgba: F,
        frame: &mut ActiveFrame,
    ) -> R {
        match self {
            QueueSyncHandle::AlreadyCopied {
                index,
                buffer,
                copy_dimensions,
                descriptors,
            } => capture_image(
                &descriptors.device,
                &buffer,
                &copy_dimensions,
                index,
                with_rgba,
            ),
            QueueSyncHandle::NotCopied {
                handle,
                copy_area,
                descriptors,
                pool,
            } => {
                let texture = as_texture(&handle);

                let buffer_dimensions = BufferDimensions::new(
                    copy_area.width() as usize,
                    copy_area.height() as usize,
                    texture.texture.format(),
                );

                let buffer = pool.take(&descriptors, buffer_dimensions.clone());
                frame.command_encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: copy_area.x_min,
                            y: copy_area.y_min,
                            z: 0,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: &buffer,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(buffer_dimensions.padded_bytes_per_row),
                            rows_per_image: None,
                        },
                    },
                    wgpu::Extent3d {
                        width: copy_area.width(),
                        height: copy_area.height(),
                        depth_or_array_layers: 1,
                    },
                );
                let index = frame.submit_direct(&descriptors);

                let image = capture_image(
                    &descriptors.device,
                    &buffer,
                    &buffer_dimensions,
                    Some(index),
                    with_rgba,
                );

                // After we've read pixels from a texture enough times, we'll store this buffer so that
                // future reads will be faster (it'll copy as part of the draw process instead)
                texture
                    .copy_count
                    .set(texture.copy_count.get().saturating_add(1));

                image
            }
        }
    }
}

pub(crate) struct CabTexturePool {
    entries: fnv::FnvHashMap<(u32, u32), Vec<(wgpu::Texture, wgpu::TextureView, u64)>>,
    total_count: usize,
    total_bytes: u64,
    clock: u64,
}

impl std::fmt::Debug for CabTexturePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CabTexturePool")
            .field("total_count", &self.total_count)
            .field("total_bytes", &self.total_bytes)
            .finish()
    }
}

impl CabTexturePool {
    pub(crate) const MAX_ENTRIES: usize = 192;
    pub(crate) const MAX_BYTES: u64 = 48 * 1024 * 1024;

    pub(crate) fn new() -> Self {
        Self {
            entries: Default::default(),
            total_count: 0,
            total_bytes: 0,
            clock: 0,
        }
    }

    pub(crate) fn pop(&mut self, w: u32, h: u32) -> Option<(wgpu::Texture, wgpu::TextureView)> {
        let bucket = self.entries.get_mut(&(w, h))?;
        let (tex, view, _) = bucket.pop()?;
        self.total_count = self.total_count.saturating_sub(1);
        self.total_bytes = self.total_bytes.saturating_sub(u64::from(w) * u64::from(h) * 4);
        if bucket.is_empty() {
            self.entries.remove(&(w, h));
        }
        Some((tex, view))
    }

    fn evict_one_lru(&mut self) -> bool {
        let mut oldest_key: Option<(u32, u32)> = None;
        let mut oldest_stamp = u64::MAX;
        for (&key, bucket) in &self.entries {
            if let Some(&(_, _, stamp)) = bucket.first() {
                if stamp < oldest_stamp {
                    oldest_stamp = stamp;
                    oldest_key = Some(key);
                }
            }
        }
        let Some(key) = oldest_key else {
            return false;
        };
        if let Some(bucket) = self.entries.get_mut(&key) {
            if !bucket.is_empty() {
                bucket.remove(0);
                self.total_count = self.total_count.saturating_sub(1);
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(u64::from(key.0) * u64::from(key.1) * 4);
            }
            if bucket.is_empty() {
                self.entries.remove(&key);
            }
            return true;
        }
        false
    }

    pub(crate) fn push(&mut self, w: u32, h: u32, tex: wgpu::Texture, view: wgpu::TextureView) {
        let bytes = u64::from(w) * u64::from(h) * 4;
        if bytes > Self::MAX_BYTES / 2 {
            return;
        }
        while (self.total_count >= Self::MAX_ENTRIES || self.total_bytes + bytes > Self::MAX_BYTES)
            && self.evict_one_lru()
        {}
        if self.total_count >= Self::MAX_ENTRIES || self.total_bytes + bytes > Self::MAX_BYTES {
            return;
        }
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        self.entries
            .entry((w, h))
            .or_default()
            .push((tex, view, stamp));
        self.total_count += 1;
        self.total_bytes += bytes;
    }

    pub(crate) fn evict_to_budget(&mut self, max_entries: usize, max_bytes: u64) {
        while (self.total_count > max_entries || self.total_bytes > max_bytes)
            && self.evict_one_lru()
        {}
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.total_count = 0;
        self.total_bytes = 0;
    }

    pub(crate) fn len(&self) -> usize {
        self.total_count
    }
}

#[derive(Debug)]
pub struct Texture {
    pub(crate) texture: wgpu::Texture,
    view: wgpu::TextureView,
    pub(crate) orig_width: u32,
    pub(crate) orig_height: u32,
    pub(crate) byte_size: u64,
    pub(crate) cab_pool: Option<std::sync::Weak<std::sync::Mutex<CabTexturePool>>>,
    repeating_linear: OnceCell<BitmapBinds>,
    repeating_nearest: OnceCell<BitmapBinds>,
    clamped_linear: OnceCell<BitmapBinds>,
    clamped_nearest: OnceCell<BitmapBinds>,
    copy_count: Cell<u8>,
}

impl Drop for Texture {
    fn drop(&mut self) {
        LIVE_TEXTURES.fetch_sub(1, Ordering::Relaxed);
        LIVE_TEXTURE_BYTES.fetch_sub(self.byte_size, Ordering::Relaxed);
        if let Some(pool_arc) = self.cab_pool.as_ref().and_then(|w| w.upgrade()) {
            if let Ok(mut pool) = pool_arc.lock() {
                pool.push(
                    self.texture.width(),
                    self.texture.height(),
                    self.texture.clone(),
                    self.view.clone(),
                );
            }
        }
    }
}

impl Texture {
    pub fn bind_group(
        &self,
        repeating: bool,
        smoothed: bool,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        handle: BitmapHandle,
        samplers: &BitmapSamplers,
    ) -> &BitmapBinds {
        let bind = match (repeating, smoothed) {
            (true, true) => &self.repeating_linear,
            (true, false) => &self.repeating_nearest,
            (false, true) => &self.clamped_linear,
            (false, false) => &self.clamped_nearest,
        };
        bind.get_or_init(|| {
            BitmapBinds::new(
                device,
                layout,
                samplers.get_sampler(repeating, smoothed),
                self.view.clone(),
                create_debug_label!("Bitmap {:?} bind group (smoothed: {})", handle.0, smoothed),
            )
        })
    }
}
