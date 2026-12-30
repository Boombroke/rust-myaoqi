use crate::backend::WgpuRenderBackend;
use crate::target::RenderTarget;
use crate::{Descriptors, GradientUniforms, PosColorVertex, PosUvVertex, as_texture};
use std::any::Any;
use std::ops::Range;
use std::sync::Arc;
use wgpu::util::DeviceExt;

use crate::buffer_builder::BufferBuilder;
use ruffle_render::backend::{ShapeHandle, ShapeHandleImpl};
use ruffle_render::bitmap::BitmapSource;
use ruffle_render::tessellator::{Bitmap, Draw as LyonDraw, DrawType as TessDrawType, Gradient};
use swf::{CharacterId, GradientInterpolation};

/// How big to make gradient textures. Larger will keep more detail, but be slower and use more memory.
const GRADIENT_SIZE: usize = 256;

const COLOR_PAGE_VERTS: u32 = 80_000;
const UV_PAGE_VERTS: u32 = 96_000;
const INDEX_PAGE_LEN: u32 = 262_144;
const UNIFORM_PAGE_BYTES: u64 = 256 * 1024;

/// Shared GPU mega-buffer page sub-allocated across hundreds of Flash vector `Mesh`es so
/// `CommandRenderer` keeps one `color_vb`, one `uv_vb`, and one `index_buffer` bound across
/// thousands of draws via `base_vertex` — slashing `vkCreateBuffer`, `BufferTracker` tracking,
/// and `vkCmdBindVertexBuffers`/`vkCmdBindIndexBuffer` calls by ~99%!
#[derive(Debug)]
pub struct MeshArenaPage {
    pub color_vb: wgpu::Buffer,
    pub uv_vb: wgpu::Buffer,
    pub index_buffer: wgpu::Buffer,
    pub uniform_buffer: wgpu::Buffer,
}

impl MeshArenaPage {
    fn new(descriptors: &Descriptors) -> Self {
        let color_vb = descriptors.device.create_buffer(&wgpu::BufferDescriptor {
            label: create_debug_label!("Mesh arena color VB").as_deref(),
            size: u64::from(COLOR_PAGE_VERTS) * size_of::<PosColorVertex>() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uv_vb = descriptors.device.create_buffer(&wgpu::BufferDescriptor {
            label: create_debug_label!("Mesh arena UV VB").as_deref(),
            size: u64::from(UV_PAGE_VERTS) * size_of::<PosUvVertex>() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let index_buffer = descriptors.device.create_buffer(&wgpu::BufferDescriptor {
            label: create_debug_label!("Mesh arena IB").as_deref(),
            size: u64::from(INDEX_PAGE_LEN) * size_of::<u32>() as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_buffer = descriptors.device.create_buffer(&wgpu::BufferDescriptor {
            label: create_debug_label!("Mesh arena gradient UBO").as_deref(),
            size: UNIFORM_PAGE_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            color_vb,
            uv_vb,
            index_buffer,
            uniform_buffer,
        }
    }
}

pub struct MeshArenaAlloc {
    pub page: Arc<MeshArenaPage>,
    pub color_base_vertex: i32,
    pub uv_base_vertex: i32,
    pub index_base: u32,
    pub uniform_base: u64,
}

#[derive(Default)]
pub struct MeshArenaAllocator {
    active: Option<Arc<MeshArenaPage>>,
    color_cursor: u32,
    uv_cursor: u32,
    index_cursor: u32,
    uniform_cursor: u64,
}

impl MeshArenaAllocator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.active = None;
        self.color_cursor = 0;
        self.uv_cursor = 0;
        self.index_cursor = 0;
        self.uniform_cursor = 0;
    }

    /// Sub-allocates a shape's color vertices, UV vertices, indices, and gradient uniforms from
    /// the active mega-buffer page. Returns `None` only for oversized shapes (> 1/2 page), which
    /// fall back seamlessly to standalone buffers.
    pub fn try_alloc_shape(
        &mut self,
        descriptors: &Descriptors,
        color_verts: &[PosColorVertex],
        uv_verts: &[PosUvVertex],
        indices: &[u32],
        uniform_bytes: &[u8],
    ) -> Option<MeshArenaAlloc> {
        let c_len = u32::try_from(color_verts.len()).ok()?;
        let u_len = u32::try_from(uv_verts.len()).ok()?;
        let i_len = u32::try_from(indices.len()).ok()?;
        let ub_len = uniform_bytes.len() as u64;
        if c_len > COLOR_PAGE_VERTS / 2
            || u_len > UV_PAGE_VERTS / 2
            || i_len > INDEX_PAGE_LEN / 2
            || ub_len > UNIFORM_PAGE_BYTES / 2
        {
            return None;
        }

        let align = u64::from(descriptors.limits.min_uniform_buffer_offset_alignment.max(4));
        let align_mask = align - 1;
        let aligned_ub_cursor = |cur: u64| -> u64 {
            if ub_len == 0 {
                cur
            } else {
                (cur + align_mask) & !align_mask
            }
        };

        let fits_active = self.active.is_some()
            && self.color_cursor + c_len <= COLOR_PAGE_VERTS
            && self.uv_cursor + u_len <= UV_PAGE_VERTS
            && self.index_cursor + i_len <= INDEX_PAGE_LEN
            && aligned_ub_cursor(self.uniform_cursor) + ub_len <= UNIFORM_PAGE_BYTES;

        if !fits_active {
            self.active = Some(Arc::new(MeshArenaPage::new(descriptors)));
            self.color_cursor = 0;
            self.uv_cursor = 0;
            self.index_cursor = 0;
            self.uniform_cursor = 0;
        }

        let page = Arc::clone(self.active.as_ref().unwrap());
        let color_base = self.color_cursor;
        let uv_base = self.uv_cursor;
        let index_base = self.index_cursor;
        let uniform_base = aligned_ub_cursor(self.uniform_cursor);

        if !color_verts.is_empty() {
            descriptors.queue.write_buffer(
                &page.color_vb,
                u64::from(color_base) * size_of::<PosColorVertex>() as u64,
                bytemuck::cast_slice(color_verts),
            );
            self.color_cursor += c_len;
        }
        if !uv_verts.is_empty() {
            descriptors.queue.write_buffer(
                &page.uv_vb,
                u64::from(uv_base) * size_of::<PosUvVertex>() as u64,
                bytemuck::cast_slice(uv_verts),
            );
            self.uv_cursor += u_len;
        }
        if !indices.is_empty() {
            descriptors.queue.write_buffer(
                &page.index_buffer,
                u64::from(index_base) * size_of::<u32>() as u64,
                bytemuck::cast_slice(indices),
            );
            self.index_cursor += i_len;
        }
        if !uniform_bytes.is_empty() {
            descriptors
                .queue
                .write_buffer(&page.uniform_buffer, uniform_base, uniform_bytes);
            // Round stored cursor up to 4-byte COPY_BUFFER_ALIGNMENT
            self.uniform_cursor = (uniform_base + ub_len + 3) & !3;
        }

        Some(MeshArenaAlloc {
            page,
            color_base_vertex: color_base as i32,
            uv_base_vertex: uv_base as i32,
            index_base,
            uniform_base,
        })
    }
}

#[derive(Debug)]
pub struct Mesh {
    pub draws: Vec<Draw>,
    pub index_buffer: wgpu::Buffer,
    pub(crate) _arena_page: Option<Arc<MeshArenaPage>>,
    pub(crate) byte_size: u64,
}

impl Drop for Mesh {
    fn drop(&mut self) {
        crate::LIVE_MESHES.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        crate::LIVE_MESH_BYTES.fetch_sub(self.byte_size, std::sync::atomic::Ordering::Relaxed);
    }
}

impl ShapeHandleImpl for Mesh {}

pub fn as_mesh(handle: &ShapeHandle) -> &Mesh {
    <dyn Any>::downcast_ref(&*handle.0).expect("Shape handle must be a WGPU ShapeData")
}

#[derive(Debug)]
pub struct PendingDraw {
    pub draw_type: PendingDrawType,
    pub is_color: bool,
    pub vertex_start: u32,
    pub num_indices: u32,
    pub num_mask_indices: u32,
    pub index_offset: u32,
}

impl PendingDraw {
    #[expect(clippy::too_many_arguments)]
    pub fn finish(
        self,
        descriptors: &Descriptors,
        color_vb: Option<&wgpu::Buffer>,
        color_base_vertex: i32,
        uv_vb: Option<&wgpu::Buffer>,
        uv_base_vertex: i32,
        index_base: u32,
        uniform_buffer: Option<&wgpu::Buffer>,
        uniform_base: u64,
        gradients: &[CommonGradient],
    ) -> Draw {
        let (vertex_buffer, base_vertex) = if self.is_color {
            let vb = color_vb.expect("Color draw must have a color vertex buffer");
            (vb.clone(), color_base_vertex + self.vertex_start as i32)
        } else {
            let vb = uv_vb.expect("UV draw must have a UV vertex buffer");
            (vb.clone(), uv_base_vertex + self.vertex_start as i32)
        };
        let vertices = 0..vertex_buffer.size();
        let idx_start = index_base + self.index_offset;
        Draw {
            draw_type: self
                .draw_type
                .finish(descriptors, uniform_buffer, uniform_base, gradients),
            vertex_buffer,
            vertices,
            base_vertex,
            indices: idx_start..(idx_start + self.num_indices),
            mask_indices: idx_start..(idx_start + self.num_mask_indices),
        }
    }
}

#[derive(Debug)]
pub struct Draw {
    pub draw_type: DrawType,
    pub vertex_buffer: wgpu::Buffer,
    pub vertices: Range<wgpu::BufferAddress>,
    pub base_vertex: i32,
    pub indices: Range<u32>,
    pub mask_indices: Range<u32>,
}

impl PendingDraw {
    #[expect(clippy::too_many_arguments)]
    pub fn new<T: RenderTarget>(
        backend: &mut WgpuRenderBackend<T>,
        source: &dyn BitmapSource,
        draw: LyonDraw,
        shape_id: CharacterId,
        draw_id: usize,
        color_verts: &mut Vec<PosColorVertex>,
        uv_verts: &mut Vec<PosUvVertex>,
        indices: &mut Vec<u32>,
    ) -> Option<Self> {
        let (is_color, vertex_start) = match &draw.draw_type {
            TessDrawType::Color => {
                let start = color_verts.len() as u32;
                color_verts.extend(draw.vertices.into_iter().map(PosColorVertex::from));
                (true, start)
            }
            TessDrawType::Gradient { matrix, .. } => {
                let start = uv_verts.len() as u32;
                uv_verts.extend(
                    draw.vertices
                        .into_iter()
                        .map(|v| PosUvVertex::from_tessellator(v, matrix)),
                );
                (false, start)
            }
            TessDrawType::Bitmap(bitmap) => {
                let start = uv_verts.len() as u32;
                uv_verts.extend(
                    draw.vertices
                        .into_iter()
                        .map(|v| PosUvVertex::from_tessellator(v, &bitmap.matrix)),
                );
                (false, start)
            }
        };

        let index_offset = indices.len() as u32;
        let index_count = draw.indices.len() as u32;
        indices.extend_from_slice(&draw.indices);
        let draw_type = match draw.draw_type {
            TessDrawType::Color => PendingDrawType::color(),
            TessDrawType::Gradient {
                matrix: _,
                gradient,
            } => PendingDrawType::gradient(gradient, shape_id, draw_id),
            TessDrawType::Bitmap(bitmap) => PendingDrawType::bitmap(bitmap, source, backend)?,
        };
        Some(PendingDraw {
            draw_type,
            is_color,
            vertex_start,
            index_offset,
            num_indices: index_count,
            num_mask_indices: draw.mask_index_count,
        })
    }
}

#[derive(Debug)]
pub enum PendingDrawType {
    Color,
    Gradient {
        gradient_index: usize,
        bind_group_label: Option<String>,
    },
    Bitmap {
        binds: BitmapBinds,
    },
}

/// Converts an RGBA color from sRGB space to linear color space.
fn srgb_to_linear(color: f32) -> f32 {
    if color <= 0.04045 {
        color / 12.92
    } else {
        f32::powf((color + 0.055) / 1.055, 2.4)
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl PendingDrawType {
    pub fn color() -> Self {
        PendingDrawType::Color
    }

    pub fn gradient(gradient_index: usize, shape_id: CharacterId, draw_id: usize) -> Self {
        let bind_group_label =
            create_debug_label!("Shape {} (gradient) draw {} bindgroup", shape_id, draw_id);
        PendingDrawType::Gradient {
            gradient_index,
            bind_group_label,
        }
    }

    pub fn bitmap<T: RenderTarget>(
        bitmap: Bitmap,
        source: &dyn BitmapSource,
        backend: &mut WgpuRenderBackend<T>,
    ) -> Option<Self> {
        let handle = source.bitmap_handle(bitmap.bitmap_id, backend)?;
        let texture = as_texture(&handle);
        let binds = texture.bind_group(
            bitmap.is_repeating,
            bitmap.is_smoothed,
            &backend.descriptors.device,
            &backend.descriptors.bind_layouts.bitmap,
            handle.clone(),
            &backend.descriptors.bitmap_samplers,
        );

        Some(PendingDrawType::Bitmap {
            binds: binds.clone(),
        })
    }

    pub fn finish(
        self,
        descriptors: &Descriptors,
        uniform_buffer: Option<&wgpu::Buffer>,
        uniform_base: u64,
        gradients: &[CommonGradient],
    ) -> DrawType {
        match self {
            PendingDrawType::Color => DrawType::Color,
            PendingDrawType::Gradient {
                gradient_index,
                bind_group_label,
            } => {
                let common = &gradients[gradient_index];
                let uniform_buffer = uniform_buffer
                    .expect("Gradient draw must have a non-empty uniform buffer");
                let bind_group = descriptors
                    .device
                    .create_bind_group(&wgpu::BindGroupDescriptor {
                        layout: &descriptors.bind_layouts.gradient,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                    buffer: uniform_buffer,
                                    offset: uniform_base + common.buffer_offset,
                                    size: wgpu::BufferSize::new(
                                        std::mem::size_of::<GradientUniforms>() as u64,
                                    ),
                                }),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&common.texture_view.0),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::Sampler(
                                    descriptors.bitmap_samplers.get_sampler(false, true),
                                ),
                            },
                        ],
                        label: bind_group_label.as_deref(),
                    });
                DrawType::Gradient { bind_group }
            }
            PendingDrawType::Bitmap { binds } => DrawType::Bitmap { binds },
        }
    }
}

#[derive(Debug)]
pub enum DrawType {
    Color,
    Gradient { bind_group: wgpu::BindGroup },
    Bitmap { binds: BitmapBinds },
}

#[derive(Debug)]
struct GradientTexView(wgpu::TextureView);

impl Drop for GradientTexView {
    fn drop(&mut self) {
        crate::LIVE_GRADIENTS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

static GRADIENT_CACHE: std::sync::OnceLock<
    std::sync::Mutex<fnv::FnvHashMap<[u8; GRADIENT_SIZE * 4], std::sync::Weak<GradientTexView>>>,
> = std::sync::OnceLock::new();

pub(crate) fn prune_gradient_cache() {
    if let Some(lock) = GRADIENT_CACHE.get() {
        if let Ok(mut map) = lock.lock() {
            map.retain(|_, weak| weak.strong_count() > 0);
            map.shrink_to_fit();
        }
    }
}

#[derive(Debug)]
pub struct CommonGradient {
    texture_view: std::sync::Arc<GradientTexView>,
    buffer_offset: wgpu::BufferAddress,
}

impl CommonGradient {
    pub fn new(
        descriptors: &Descriptors,
        gradient: Gradient,
        uniform_buffers: &mut BufferBuilder,
    ) -> Self {
        let colors = if gradient.records.is_empty() {
            [0; GRADIENT_SIZE * 4]
        } else {
            let mut colors = [0; GRADIENT_SIZE * 4];
            let mut last = 0;
            let mut next;

            let convert = if gradient.interpolation == GradientInterpolation::LinearRgb {
                |c| srgb_to_linear(c / 255.0) * 255.0
            } else {
                |c| c
            };

            for t in 0..GRADIENT_SIZE {
                if last + 1 < gradient.records.len()
                    && t > gradient.records[last + 1].ratio as usize
                {
                    last += 1;
                }
                next = (last + 1).min(gradient.records.len() - 1);

                assert!(last == next || last + 1 == next);

                let last_record = &gradient.records[last];
                let next_record = &gradient.records[next];

                let a = if t <= last_record.ratio as usize || last_record.ratio == next_record.ratio
                {
                    // We are before the first gradient record,
                    // or this record's ratio is equal to the next one,
                    // meaning we need to do a full stop of this color for 1 pixel.
                    0.0
                } else if t > next_record.ratio as usize {
                    // We are after the last record
                    1.0
                } else {
                    (t as f32 - last_record.ratio as f32)
                        / (next_record.ratio as f32 - last_record.ratio as f32)
                };

                colors[t * 4] = lerp(
                    convert(last_record.color.r as f32),
                    convert(next_record.color.r as f32),
                    a,
                ) as u8;
                colors[(t * 4) + 1] = lerp(
                    convert(last_record.color.g as f32),
                    convert(next_record.color.g as f32),
                    a,
                ) as u8;
                colors[(t * 4) + 2] = lerp(
                    convert(last_record.color.b as f32),
                    convert(next_record.color.b as f32),
                    a,
                ) as u8;
                colors[(t * 4) + 3] =
                    lerp(last_record.color.a as f32, next_record.color.a as f32, a) as u8;
            }

            colors
        };
        let cache = GRADIENT_CACHE.get_or_init(|| std::sync::Mutex::new(Default::default()));
        let cached_view = cache
            .lock()
            .ok()
            .and_then(|map| map.get(&colors).and_then(|w| w.upgrade()));

        let texture_view = if let Some(existing) = cached_view {
            existing
        } else {
            let texture = descriptors.device.create_texture_with_data(
                &descriptors.queue,
                &wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d {
                        width: GRADIENT_SIZE as u32,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &colors[..],
            );
            let view = texture.create_view(&Default::default());
            crate::LIVE_GRADIENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let arc = std::sync::Arc::new(GradientTexView(view));
            if let Ok(mut map) = cache.lock() {
                if map.len() > 2048 {
                    map.retain(|_, weak| weak.strong_count() > 0);
                }
                map.insert(colors, std::sync::Arc::downgrade(&arc));
            }
            arc
        };

        let buffer_offset = uniform_buffers
            .add(&[GradientUniforms::from(gradient)])
            .expect("Mesh uniform buffer was too large!")
            .start;

        Self {
            texture_view,
            buffer_offset,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BitmapBinds {
    pub bind_group: wgpu::BindGroup,
}

impl BitmapBinds {
    pub fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        texture_view: wgpu::TextureView,
        label: Option<String>,
    ) -> Self {
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
            label: label.as_deref(),
        });
        Self { bind_group }
    }
}
