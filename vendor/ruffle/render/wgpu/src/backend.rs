use crate::buffer_builder::BufferBuilder;
use crate::buffer_pool::{BufferPool, TexturePool};
use crate::context3d::WgpuContext3D;
use crate::filters::FilterSource;
use crate::mesh::{CommonGradient, Mesh, MeshArenaAllocator, PendingDraw};
use crate::pixel_bender::{ShaderMode, run_pixelbender_shader_impl};
use crate::surface::buffers::ChunkBuffers;
use crate::surface::{LayerRef, Surface};
use crate::target::{MaybeOwnedBuffer, TextureTarget};
use crate::target::{RenderTargetFrame, TextureBufferInfo};
use crate::utils::{BufferDimensions, run_copy_pipeline};
use crate::{
    Descriptors, Error, QueueSyncHandle, RenderTarget, SwapChainTarget, Texture, as_texture,
    format_list, get_backend_names,
};
use ruffle_render::backend::{
    BitmapCacheEntry, Context3D, Context3DProfile, PixelBenderOutput, PixelBenderTarget,
    RenderMemoryStats,
};
use ruffle_render::backend::{RenderBackend, ShapeHandle, ViewportDimensions};
use ruffle_render::bitmap::{
    Bitmap, BitmapFormat, BitmapHandle, BitmapSource, PixelRegion, RgbaBufRead, SyncHandle,
};
use ruffle_render::commands::CommandList;
use ruffle_render::error::Error as BitmapError;
use ruffle_render::filters::Filter;
use ruffle_render::pixel_bender::{PixelBenderShader, PixelBenderShaderHandle};
use ruffle_render::pixel_bender_support::PixelBenderShaderArgument;
use ruffle_render::quality::StageQuality;
use ruffle_render::shape_utils::DistilledShape;
use ruffle_render::tessellator::ShapeTessellator;
use std::any::Any;
use std::borrow::Cow;
use std::cell::Cell;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use swf::Color;

static MSHC_CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();
static MSHC_WRITE_TX: OnceLock<std::sync::mpsc::SyncSender<(PathBuf, Vec<u8>)>> = OnceLock::new();

/// Configures the persistent on-disk Lyon vector mesh (`.mshc`) cache directory so complex
/// Flash shapes load in ~0.03 ms on revisits & after idle GPU eviction with zero CPU tessellation.
pub fn set_mshc_cache_dir(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let _ = MSHC_CACHE_DIR.set(dir);
    let _ = MSHC_WRITE_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(PathBuf, Vec<u8>)>(512);
        let _ = std::thread::Builder::new()
            .name("aoqi-mshc-writer".to_owned())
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
use tracing::instrument;
use wgpu::SubmissionIndex;
use wgpu_profiler::{GpuProfiler, GpuProfilerSettings};

/// Creates a wgpu instance with Ruffle's required configuration.
///
/// This disables indirect call validation because wgpu's validation runs a compute
/// shader that uses `array<u32>`, which requires the `DYNAMIC_ARRAY_SIZE` feature.
/// However, wgpu runs this shader without first checking if the device supports
/// that feature, causing device creation to fail on GPUs that lack it.
/// Since Ruffle doesn't use indirect draws, disabling this validation has no
/// functional impact.
///
/// See <https://github.com/gfx-rs/wgpu/issues/8799>
pub fn create_wgpu_instance(
    backends: wgpu::Backends,
    backend_options: wgpu::BackendOptions,
    display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>,
) -> wgpu::Instance {
    let descriptor = match display {
        Some(display) => wgpu::InstanceDescriptor::new_with_display_handle(display),
        None => wgpu::InstanceDescriptor::new_without_display_handle(),
    };
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        flags: wgpu::InstanceFlags::default()
            .difference(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL)
            .with_env(),
        backend_options,
        ..descriptor
    })
}

pub struct WgpuRenderBackend<T: RenderTarget> {
    pub(crate) descriptors: Arc<Descriptors>,
    target: T,
    surface: Surface,
    meshes: Vec<Mesh>,
    shape_tessellator: ShapeTessellator,
    // This is currently unused - we just store it to report in
    // `get_viewport_dimensions`
    viewport_scale_factor: f64,
    texture_pool: TexturePool,
    offscreen_texture_pool: TexturePool,
    cab_texture_pool: Arc<std::sync::Mutex<crate::CabTexturePool>>,
    pub(crate) offscreen_buffer_pool: Arc<BufferPool<wgpu::Buffer, BufferDimensions>>,
    chunk_buffers: ChunkBuffers,
    mesh_arena: MeshArenaAllocator,
    cab_pipelines_1x: Arc<crate::Pipelines>,
    active_frame: ActiveFrame,
    profiler: GpuProfiler,
    max_bitmap_dimension: u32,
}

impl WgpuRenderBackend<SwapChainTarget> {
    #[cfg(target_family = "wasm")]
    pub async fn for_canvas(
        canvas: web_sys::HtmlCanvasElement,
        webgpu: bool,
    ) -> Result<Self, Error> {
        let backends = if webgpu {
            wgpu::Backends::BROWSER_WEBGPU
        } else {
            wgpu::Backends::GL
        };
        let instance = create_wgpu_instance(
            backends,
            wgpu::BackendOptions {
                gl: wgpu::GlBackendOptions {
                    // See <https://github.com/gfx-rs/wgpu/releases/tag/v25.0.0>
                    fence_behavior: wgpu::GlFenceBehavior::AutoFinish,
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
        );
        let surface = instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas))?;
        let (adapter, device, queue) = request_adapter_and_device(
            backends,
            &instance,
            Some(&surface),
            wgpu::PowerPreference::HighPerformance,
        )
        .await?;
        let descriptors = Descriptors::new(instance, adapter, device, queue);
        let target =
            SwapChainTarget::new(surface, &descriptors.adapter, (1, 1), &descriptors.device);
        Self::new(Arc::new(descriptors), target)
    }

    /// # Safety
    ///  See [`wgpu::SurfaceTargetUnsafe`] variants for safety requirements.
    ///
    /// Since wgpu 29, a display handle is needed at instance creation time:
    /// pass one via `display`, or make sure the `window` target carries a raw
    /// display handle (note that `SurfaceTargetUnsafe::from_window` does not
    /// provide one). Prefer passing `display` - some backends (e.g. GL via
    /// EGL) select their platform when the instance is created, before the
    /// target's display handle is seen.
    #[cfg(not(target_family = "wasm"))]
    pub unsafe fn for_window_unsafe(
        window: wgpu::SurfaceTargetUnsafe,
        size: (u32, u32),
        backend: wgpu::Backends,
        power_preference: wgpu::PowerPreference,
        display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>,
    ) -> Result<Self, Error> {
        if wgpu::Backends::SECONDARY.contains(backend) {
            tracing::warn!(
                "{} graphics backend support may not be fully supported.",
                format_list(&get_backend_names(backend), "and")
            );
        }
        let instance = create_wgpu_instance(backend, wgpu::BackendOptions::default(), display);
        let surface = unsafe { instance.create_surface_unsafe(window)? };
        let (adapter, device, queue) = futures::executor::block_on(request_adapter_and_device(
            backend,
            &instance,
            Some(&surface),
            power_preference,
        ))?;
        let descriptors = Descriptors::new(instance, adapter, device, queue);
        let target = SwapChainTarget::new(surface, &descriptors.adapter, size, &descriptors.device);
        Self::new(Arc::new(descriptors), target)
    }

    /// # Safety
    ///  See [`wgpu::SurfaceTargetUnsafe`] variants for safety requirements.
    #[cfg(not(target_family = "wasm"))]
    pub unsafe fn recreate_surface_unsafe(
        &mut self,
        window: wgpu::SurfaceTargetUnsafe,
        size: (u32, u32),
    ) -> Result<(), Error> {
        let descriptors = &self.descriptors;
        let surface = unsafe { descriptors.wgpu_instance.create_surface_unsafe(window)? };
        self.target =
            SwapChainTarget::new(surface, &descriptors.adapter, size, &descriptors.device);
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
impl WgpuRenderBackend<crate::target::TextureTarget> {
    pub fn for_offscreen(
        size: (u32, u32),
        backend: wgpu::Backends,
        power_preference: wgpu::PowerPreference,
    ) -> Result<Self, Error> {
        if wgpu::Backends::SECONDARY.contains(backend) {
            tracing::warn!(
                "{} graphics backend support may not be fully supported.",
                format_list(&get_backend_names(backend), "and")
            );
        }
        let instance = create_wgpu_instance(backend, wgpu::BackendOptions::default(), None);
        let (adapter, device, queue) = futures::executor::block_on(request_adapter_and_device(
            backend,
            &instance,
            None,
            power_preference,
        ))?;
        let descriptors = Descriptors::new(instance, adapter, device, queue);
        let target = crate::target::TextureTarget::new(&descriptors.device, size)?;
        Self::new(Arc::new(descriptors), target)
    }

    pub fn capture_frame(&self) -> Option<image::RgbaImage> {
        use crate::utils::buffer_to_image;
        if let Some(buffer) = &self.target.buffer {
            let (buffer, dimensions) = buffer.buffer.inner();
            Some(buffer_to_image(
                &self.descriptors.device,
                buffer,
                dimensions,
                None,
                self.target.size,
            ))
        } else {
            None
        }
    }
}

impl<T: RenderTarget> WgpuRenderBackend<T> {
    pub fn new(descriptors: Arc<Descriptors>, target: T) -> Result<Self, Error> {
        if target.width() > descriptors.limits.max_texture_dimension_2d
            || target.height() > descriptors.limits.max_texture_dimension_2d
        {
            return Err(format!(
                "Render target texture cannot be larger than {}px on either dimension (requested {} x {})",
                descriptors.limits.max_texture_dimension_2d,
                target.width(),
                target.height()
            )
                .into());
        }

        let surface = Surface::new(
            &descriptors,
            StageQuality::Low,
            target.width(),
            target.height(),
            target.format(),
        );

        let offscreen_buffer_pool = BufferPool::new(Box::new(
            |descriptors: &Descriptors, dimensions: &BufferDimensions| {
                descriptors.device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: dimensions.size(),
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                })
            },
        ));

        let chunk_buffers = ChunkBuffers::new(&descriptors);
        let cab_pipelines_1x = descriptors.pipelines(1, wgpu::TextureFormat::Rgba8Unorm);
        let active_frame = ActiveFrame::new(&descriptors);

        let profiler_settings = GpuProfilerSettings {
            enable_timer_queries: cfg!(feature = "profile-with-tracy"),
            enable_debug_groups: cfg!(feature = "render_debug_labels"),
            ..Default::default()
        };
        #[cfg(feature = "profile-with-tracy")]
        let profiler = GpuProfiler::new_with_tracy_client(
            profiler_settings,
            descriptors.backend,
            &descriptors.device,
            &descriptors.queue,
        )?;
        #[cfg(not(feature = "profile-with-tracy"))]
        let profiler = GpuProfiler::new(&descriptors.device, profiler_settings)?;

        let max_bitmap_dimension = descriptors.limits.max_texture_dimension_2d;
        Ok(Self {
            descriptors,
            target,
            surface,
            meshes: Vec::new(),
            shape_tessellator: ShapeTessellator::new(),
            viewport_scale_factor: 1.0,
            texture_pool: TexturePool::new(),
            offscreen_texture_pool: TexturePool::new(),
            cab_texture_pool: Arc::new(std::sync::Mutex::new(crate::CabTexturePool::new())),
            offscreen_buffer_pool: Arc::new(offscreen_buffer_pool),
            chunk_buffers,
            mesh_arena: MeshArenaAllocator::new(),
            cab_pipelines_1x,
            active_frame,
            profiler,
            max_bitmap_dimension,
        })
    }

    fn register_shape_internal(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
        scale: f32,
    ) -> Mesh {
        let shape_id = shape.id;
        let lyon_mesh = if let Some(cache_dir) = MSHC_CACHE_DIR.get() {
            let (h1, h2) =
                ruffle_render::tessellator::hash_distilled_shape(&shape, bitmap_source, scale);
            let cache_path = cache_dir.join(format!("{h1:016x}{h2:016x}.mshc"));
            if let Some(cached) = std::fs::read(&cache_path)
                .ok()
                .and_then(|b| ruffle_render::tessellator::Mesh::from_cache_bytes(&b))
            {
                cached
            } else {
                let mesh = self
                    .shape_tessellator
                    .tessellate_shape_with_scale(shape, bitmap_source, scale);
                if mesh.total_vertices() >= 48
                    && let Some(tx) = MSHC_WRITE_TX.get()
                {
                    let bytes = mesh.to_cache_bytes();
                    let _ = tx.try_send((cache_path, bytes));
                }
                mesh
            }
        } else {
            self.shape_tessellator
                .tessellate_shape_with_scale(shape, bitmap_source, scale)
        };

        let mut draws = Vec::with_capacity(lyon_mesh.draws.len());
        let mut uniform_buffer = BufferBuilder::new(
            &self.descriptors.limits,
            self.descriptors.limits.min_uniform_buffer_offset_alignment,
        );
        let mut color_verts = Vec::new();
        let mut uv_verts = Vec::new();
        let mut indices = Vec::new();
        let mut gradients = Vec::with_capacity(lyon_mesh.gradients.len());

        for gradient in lyon_mesh.gradients {
            gradients.push(CommonGradient::new(
                &self.descriptors,
                gradient,
                &mut uniform_buffer,
            ));
        }

        for draw in lyon_mesh.draws {
            let draw_id = draws.len();
            if let Some(draw) = PendingDraw::new(
                self,
                bitmap_source,
                draw,
                shape_id,
                draw_id,
                &mut color_verts,
                &mut uv_verts,
                &mut indices,
            ) {
                draws.push(draw);
            }
        }

        let color_bytes = color_verts.len() * size_of::<crate::PosColorVertex>();
        let uv_bytes = uv_verts.len() * size_of::<crate::PosUvVertex>();
        let index_bytes = indices.len() * size_of::<u32>();
        let uniform_bytes = if !gradients.is_empty() && uniform_buffer.len() > 0 {
            uniform_buffer.as_bytes()
        } else {
            &[]
        };
        let mesh_bytes = (uniform_bytes.len() + color_bytes + uv_bytes + index_bytes) as u64;

        let (arena_page, index_buffer, draws) = if let Some(alloc) = self.mesh_arena.try_alloc_shape(
            &self.descriptors,
            &color_verts,
            &uv_verts,
            &indices,
            uniform_bytes,
        ) {
            let finished_draws = draws
                .into_iter()
                .map(|d| {
                    d.finish(
                        &self.descriptors,
                        Some(&alloc.page.color_vb),
                        alloc.color_base_vertex,
                        Some(&alloc.page.uv_vb),
                        alloc.uv_base_vertex,
                        alloc.index_base,
                        if uniform_bytes.is_empty() {
                            None
                        } else {
                            Some(&alloc.page.uniform_buffer)
                        },
                        alloc.uniform_base,
                        &gradients,
                    )
                })
                .collect();
            let ib = alloc.page.index_buffer.clone();
            (Some(alloc.page), ib, finished_draws)
        } else {
            use wgpu::util::DeviceExt;
            let standalone_uniform = if !uniform_bytes.is_empty() {
                Some(uniform_buffer.finish(
                    &self.descriptors.device,
                    create_debug_label!("Shape {} uniforms", shape_id),
                    wgpu::BufferUsages::UNIFORM,
                ))
            } else {
                None
            };
            let standalone_color_vb = if !color_verts.is_empty() {
                Some(
                    self.descriptors
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: create_debug_label!("Shape {} color vertices", shape_id)
                                .as_deref(),
                            contents: bytemuck::cast_slice(&color_verts),
                            usage: wgpu::BufferUsages::VERTEX,
                        }),
                )
            } else {
                None
            };
            let standalone_uv_vb = if !uv_verts.is_empty() {
                Some(
                    self.descriptors
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: create_debug_label!("Shape {} UV vertices", shape_id).as_deref(),
                            contents: bytemuck::cast_slice(&uv_verts),
                            usage: wgpu::BufferUsages::VERTEX,
                        }),
                )
            } else {
                None
            };
            let standalone_ib =
                self.descriptors
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: create_debug_label!("Shape {} indices", shape_id).as_deref(),
                        contents: bytemuck::cast_slice(&indices),
                        usage: wgpu::BufferUsages::INDEX,
                    });
            let finished_draws = draws
                .into_iter()
                .map(|d| {
                    d.finish(
                        &self.descriptors,
                        standalone_color_vb.as_ref(),
                        0,
                        standalone_uv_vb.as_ref(),
                        0,
                        0,
                        standalone_uniform.as_ref(),
                        0,
                        &gradients,
                    )
                })
                .collect();
            (None, standalone_ib, finished_draws)
        };

        crate::record_mesh_alloc(mesh_bytes);
        Mesh {
            draws,
            index_buffer,
            _arena_page: arena_page,
            byte_size: mesh_bytes,
        }
    }

    fn clamp_bitmap(&self, bitmap: &mut Bitmap) -> bool {
        let max_size = self
            .max_bitmap_dimension
            .clamp(64, self.descriptors.limits.max_texture_dimension_2d);
        let src_w = bitmap.width();
        let src_h = bitmap.height();
        if src_w > max_size || src_h > max_size {
            let ratio = src_w as f32 / src_h.max(1) as f32;
            let mut dst_w = src_w;
            let mut dst_h = src_h;
            if dst_w > max_size {
                dst_w = max_size;
                dst_h = ((max_size as f32 / ratio) as u32).max(1);
            }
            if dst_h > max_size {
                dst_h = max_size;
                dst_w = ((max_size as f32 * ratio) as u32).max(1);
            }
            // Fast O(dst_w * dst_h) 2x2 integer box-sampled downscaler (~100x faster than
            // `image::imageops::resize` under opt-level="s", eliminating multi-second stalls
            // when Aoqi loads hundreds of large spritesheets in one frame).
            let src = bitmap.data();
            let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
            let src_stride = (src_w as usize) * 4;
            let sw_max = src_w.saturating_sub(1) as usize;
            let sh_max = src_h.saturating_sub(1) as usize;
            for y in 0..(dst_h as usize) {
                let sy0 = (y * (src_h as usize)) / (dst_h as usize);
                let sy1 = (sy0 + 1).min(sh_max);
                let row0 = sy0 * src_stride;
                let row1 = sy1 * src_stride;
                let dst_row = y * (dst_w as usize) * 4;
                for x in 0..(dst_w as usize) {
                    let sx0 = (x * (src_w as usize)) / (dst_w as usize);
                    let sx1 = (sx0 + 1).min(sw_max);
                    let p00 = row0 + sx0 * 4;
                    let p10 = row0 + sx1 * 4;
                    let p01 = row1 + sx0 * 4;
                    let p11 = row1 + sx1 * 4;
                    let o = dst_row + x * 4;
                    for c in 0..4 {
                        let sum = u32::from(src[p00 + c])
                            + u32::from(src[p10 + c])
                            + u32::from(src[p01 + c])
                            + u32::from(src[p11 + c]);
                        dst[o + c] = ((sum + 2) >> 2) as u8;
                    }
                }
            }
            *bitmap = Bitmap::new(dst_w, dst_h, BitmapFormat::Rgba, dst);
            true
        } else {
            false
        }
    }

    fn register_bitmap_with_usage(
        &mut self,
        bitmap: Bitmap<'_>,
        usage: wgpu::TextureUsages,
    ) -> Result<BitmapHandle, BitmapError> {
        let orig_width = bitmap.width().max(1);
        let orig_height = bitmap.height().max(1);
        let mut bitmap = bitmap.to_rgba();

        self.clamp_bitmap(&mut bitmap);

        let extent = wgpu::Extent3d {
            width: bitmap.width().max(1),
            height: bitmap.height().max(1),
            depth_or_array_layers: 1,
        };
        let byte_size = u64::from(extent.width) * u64::from(extent.height) * 4;

        let texture_label = create_debug_label!("Bitmap");
        let texture = self
            .descriptors
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: texture_label.as_deref(),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
                usage,
            });

        self.descriptors.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: Default::default(),
                aspect: wgpu::TextureAspect::All,
            },
            bitmap.data(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * extent.width),
                rows_per_image: None,
            },
            extent,
        );

        crate::record_texture_alloc(byte_size);
        let handle = BitmapHandle(Arc::new(Texture {
            view: texture.create_view(&Default::default()),
            texture,
            orig_width,
            orig_height,
            byte_size,
            cab_pool: None,
            repeating_linear: Default::default(),
            repeating_nearest: Default::default(),
            clamped_linear: Default::default(),
            clamped_nearest: Default::default(),
            copy_count: Cell::new(0),
        }));

        Ok(handle)
    }

    pub fn descriptors(&self) -> &Arc<Descriptors> {
        &self.descriptors
    }

    pub fn target(&self) -> &T {
        &self.target
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.descriptors.device
    }

    pub fn make_queue_sync_handle(
        &self,
        target: TextureTarget,
        index: Option<SubmissionIndex>,
        destination: BitmapHandle,
        copy_area: PixelRegion,
    ) -> Box<QueueSyncHandle> {
        match target.take_buffer() {
            None => Box::new(QueueSyncHandle::NotCopied {
                handle: destination,
                copy_area,
                descriptors: self.descriptors.clone(),
                pool: self.offscreen_buffer_pool.clone(),
            }),
            Some(TextureBufferInfo {
                buffer: MaybeOwnedBuffer::Borrowed(buffer, copy_dimensions),
                ..
            }) => Box::new(QueueSyncHandle::AlreadyCopied {
                index,
                buffer,
                copy_dimensions,
                descriptors: self.descriptors.clone(),
            }),
            Some(TextureBufferInfo {
                buffer: MaybeOwnedBuffer::Owned(..),
                ..
            }) => unreachable!("Buffer must be Borrowed as it was set to be Borrowed earlier"),
        }
    }
}

impl<T: RenderTarget + 'static> RenderBackend for WgpuRenderBackend<T> {
    fn set_viewport_dimensions(&mut self, dimensions: ViewportDimensions) {
        // Avoid panics from creating 0-sized framebuffers.
        // TODO: find a way to bubble an error when the size is too large
        let width = std::cmp::max(
            std::cmp::min(
                dimensions.width,
                self.descriptors.limits.max_texture_dimension_2d,
            ),
            1,
        );
        let height = std::cmp::max(
            std::cmp::min(
                dimensions.height,
                self.descriptors.limits.max_texture_dimension_2d,
            ),
            1,
        );
        self.target.resize(&self.descriptors.device, width, height);

        self.surface = Surface::new(
            &self.descriptors,
            self.surface.quality(),
            width,
            height,
            self.target.format(),
        );

        self.viewport_scale_factor = dimensions.scale_factor;
        self.texture_pool = TexturePool::new();
    }

    fn create_context3d(
        &mut self,
        profile: Context3DProfile,
    ) -> Result<Box<dyn Context3D>, BitmapError> {
        Ok(Box::new(WgpuContext3D::new(
            self.descriptors.clone(),
            profile,
        )))
    }

    fn debug_info(&self) -> Cow<'static, str> {
        let mut result = vec![];
        result.push("Renderer: wgpu".to_string());

        let info = self.descriptors.adapter.get_info();
        result.push(format!("Adapter Backend: {:?}", info.backend));
        result.push(format!("Adapter Name: {:?}", info.name));
        result.push(format!("Adapter Device Type: {:?}", info.device_type));
        result.push(format!("Adapter Driver Name: {:?}", info.driver));
        result.push(format!("Adapter Driver Info: {:?}", info.driver_info));

        let enabled_features = self.descriptors.device.features();
        let available_features = self.descriptors.adapter.features() - enabled_features;
        let current_limits = &self.descriptors.limits;

        result.push(format!("Enabled features: {enabled_features:?}"));
        result.push(format!("Available features: {available_features:?}"));
        result.push(format!("Current limits: {current_limits:?}"));
        result.push(format!("Surface quality: {}", self.surface.quality()));
        result.push(format!("Surface samples: {}", self.surface.sample_count()));
        result.push(format!("Surface size: {:?}", self.surface.size()));

        Cow::Owned(result.join("\n"))
    }

    fn name(&self) -> &'static str {
        if cfg!(target_family = "wasm") {
            let info = self.descriptors.adapter.get_info();
            if info.backend == wgpu::Backend::BrowserWebGpu {
                "webgpu"
            } else {
                "wgpu-webgl"
            }
        } else {
            "wgpu"
        }
    }

    fn set_quality(&mut self, quality: StageQuality) {
        self.surface = Surface::new(
            &self.descriptors,
            quality,
            self.surface.size().width,
            self.surface.size().height,
            self.target.format(),
        );
    }

    fn viewport_dimensions(&self) -> ViewportDimensions {
        ViewportDimensions {
            width: self.target.width(),
            height: self.target.height(),
            scale_factor: self.viewport_scale_factor,
        }
    }

    #[instrument(level = "debug", skip_all)]
    fn register_shape(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
    ) -> ShapeHandle {
        let mesh = self.register_shape_internal(shape, bitmap_source, 1.0);
        ShapeHandle(Arc::new(mesh))
    }

    #[instrument(level = "debug", skip_all)]
    fn register_shape_with_scale(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
        scale: f32,
    ) -> ShapeHandle {
        let mesh = self.register_shape_internal(shape, bitmap_source, scale);
        ShapeHandle(Arc::new(mesh))
    }

    #[instrument(level = "debug", skip_all)]
    fn submit_frame(
        &mut self,
        clear: Color,
        commands: CommandList,
        cache_entries: Vec<BitmapCacheEntry>,
    ) {
        self.texture_pool.advance_frame();
        self.offscreen_texture_pool.advance_frame();
        let Some(frame_output) = self.target.get_next_texture() else {
            // Attempt to recreate the swap chain in this case.
            self.target.resize(
                &self.descriptors.device,
                self.target.width(),
                self.target.height(),
            );
            return;
        };

        let xray = crate::perf_xray_timing_enabled();
        let t_cab = xray.then(std::time::Instant::now);
        for entry in cache_entries {
            let texture = as_texture(&entry.handle);
            let surface = if entry.filters.is_empty() && self.surface.sample_count() > 1 {
                let samples = self.surface.sample_count();
                Surface::with_pipelines(
                    self.surface.quality(),
                    samples,
                    texture.texture.width(),
                    texture.texture.height(),
                    wgpu::TextureFormat::Rgba8Unorm,
                    self.descriptors
                        .pipelines(samples, wgpu::TextureFormat::Rgba8Unorm),
                )
            } else {
                Surface::with_pipelines(
                    StageQuality::Low,
                    1,
                    texture.texture.width(),
                    texture.texture.height(),
                    wgpu::TextureFormat::Rgba8Unorm,
                    Arc::clone(&self.cab_pipelines_1x),
                )
            };
            if entry.filters.is_empty() {
                surface.draw_commands(
                    RenderTargetMode::ExistingWithColor(
                        texture.texture.clone(),
                        texture.view.clone(),
                        wgpu::Color {
                            r: f64::from(entry.clear.r) / 255.0,
                            g: f64::from(entry.clear.g) / 255.0,
                            b: f64::from(entry.clear.b) / 255.0,
                            a: f64::from(entry.clear.a) / 255.0,
                        },
                    ),
                    &self.descriptors,
                    &self.meshes,
                    entry.commands,
                    &mut self.active_frame.staging_belt,
                    &mut self.chunk_buffers,
                    &mut self
                        .profiler
                        .scope("Draw to CAB", &mut self.active_frame.command_encoder),
                    LayerRef::None,
                    &mut self.offscreen_texture_pool,
                );
            } else {
                let mut scope = self
                    .profiler
                    .scope("Filters", &mut self.active_frame.command_encoder);
                // We're relying on there being no impotent filters here,
                // so that we can safely start by using the actual CAB texture.
                // It's guaranteed that at least one filter would have used it and moved the target to something else,
                // letting us safely copy back to it later.
                let mut target = surface.draw_commands(
                    RenderTargetMode::ExistingWithColor(
                        texture.texture.clone(),
                        texture.view.clone(),
                        wgpu::Color {
                            r: f64::from(entry.clear.r) / 255.0,
                            g: f64::from(entry.clear.g) / 255.0,
                            b: f64::from(entry.clear.b) / 255.0,
                            a: f64::from(entry.clear.a) / 255.0,
                        },
                    ),
                    &self.descriptors,
                    &self.meshes,
                    entry.commands,
                    &mut self.active_frame.staging_belt,
                    &mut self.chunk_buffers,
                    &mut scope.scope("Draw to CAB"),
                    LayerRef::None,
                    &mut self.offscreen_texture_pool,
                );
                for filter in entry.filters {
                    target = self.descriptors.filters.apply(
                        &self.descriptors,
                        &mut scope.scope(filter.name()),
                        &mut self.offscreen_texture_pool,
                        &mut self.active_frame.staging_belt,
                        FilterSource::for_command_target(&target),
                        filter,
                    );
                }
                if target.color_texture().sample_count() == 1
                    && target.color_texture().format() == texture.texture.format()
                    && target.width() == texture.texture.width()
                    && target.height() == texture.texture.height()
                {
                    scope.copy_texture_to_texture(
                        target.color_texture().as_image_copy(),
                        texture.texture.as_image_copy(),
                        texture.texture.size(),
                    );
                } else {
                    run_copy_pipeline(
                        &self.descriptors,
                        texture.texture.format(),
                        &texture.texture.create_view(&Default::default()),
                        target.color_view(),
                        target.color_texture().sample_count(),
                        &mut scope.scope("Copy filtered to CAB"),
                    );
                }
            }
            // Periodically flush GPU work to prevent OOM when many cache entries
            // accumulate (e.g. when a large container's cacheAsBitmap is skipped
            // but its hundreds of children each have their own bitmap caches).
            self.active_frame.maybe_flush(&self.descriptors);
        }

        if let Some(t) = t_cab {
            crate::SUBMIT_CAB_US.fetch_add(
                t.elapsed().as_micros() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }

        let t_draw = xray.then(std::time::Instant::now);
        let clear_color = wgpu::Color {
            r: f64::from(clear.r) / 255.0,
            g: f64::from(clear.g) / 255.0,
            b: f64::from(clear.b) / 255.0,
            a: f64::from(clear.a) / 255.0,
        };
        if let Some((direct_tex, direct_view)) = frame_output.direct_render_target() {
            // Direct-to-stage-texture fast path for BOTH 1x (Balanced) and 4x MSAA (HighQuality):
            // CommandTarget::new resolves 4x MSAA straight into `direct_view`, skipping both the
            // 8 MB fullscreen intermediate ResolveBuffer and the fullscreen `run_copy_pipeline` pass!
            let _ = self.surface.draw_commands(
                RenderTargetMode::ExistingWithColor(direct_tex, direct_view, clear_color),
                &self.descriptors,
                &self.meshes,
                commands,
                &mut self.active_frame.staging_belt,
                &mut self.chunk_buffers,
                &mut self
                    .profiler
                    .scope("Frame commands", &mut self.active_frame.command_encoder),
                LayerRef::None,
                &mut self.texture_pool,
            );
        } else {
            self.surface.draw_commands_and_copy_to(
                frame_output.view(),
                RenderTargetMode::FreshWithColor(clear_color),
                &self.descriptors,
                &mut self.active_frame.staging_belt,
                &mut self.chunk_buffers,
                &mut self
                    .profiler
                    .scope("Frame commands", &mut self.active_frame.command_encoder),
                &self.meshes,
                commands,
                LayerRef::None,
                &mut self.texture_pool,
            );
        }
        self.profiler
            .resolve_queries(&mut self.active_frame.command_encoder);
        if let Some(t) = t_draw {
            crate::SUBMIT_DRAW_US.fetch_add(
                t.elapsed().as_micros() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }

        let t_qsub = xray.then(std::time::Instant::now);
        self.active_frame
            .submit_for_target(&self.descriptors, &self.target, frame_output);
        if let Some(t) = t_qsub {
            crate::SUBMIT_QUEUE_US.fetch_add(
                t.elapsed().as_micros() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
            crate::SUBMIT_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // Frame-aged LRU eviction: NEVER wipe render targets used in the current/previous
        // frame (fixes 500MB/frame vkCreateImage thrashing!), while bounding stale filter pools.
        self.offscreen_texture_pool
            .evict_stale(2, 10, 24 * 1024 * 1024);
        self.texture_pool
            .evict_stale(6, 8, 32 * 1024 * 1024);
        self.profiler
            .end_frame()
            .expect("Frame should end successfully");
        let timestamp_period = self.descriptors.queue.get_timestamp_period();
        self.profiler.process_finished_frame(timestamp_period);
    }

    #[instrument(level = "debug", skip_all)]
    fn register_bitmap(&mut self, bitmap: Bitmap<'_>) -> Result<BitmapHandle, BitmapError> {
        crate::CREATED_BITMAP_TEXTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.register_bitmap_with_usage(
            bitmap,
            wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC,
        )
    }

    #[instrument(level = "debug", skip_all)]
    fn register_static_bitmap(&mut self, bitmap: Bitmap<'_>) -> Result<BitmapHandle, BitmapError> {
        crate::CREATED_STATIC_TEXTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Static SWF library bitmaps are never rendered into; omitting RENDER_ATTACHMENT
        // avoids 64KB–256KB render-target alignment padding and WDDM shadow allocations.
        self.register_bitmap_with_usage(
            bitmap,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        )
    }

    fn set_max_bitmap_dimension(&mut self, max_dim: u32) {
        self.max_bitmap_dimension = max_dim.clamp(64, self.descriptors.limits.max_texture_dimension_2d);
    }

    fn trim_memory(&mut self) {
        self.texture_pool.clear();
        self.offscreen_texture_pool.clear();
        self.offscreen_buffer_pool.clear();
        self.mesh_arena.reset();
        if let Ok(mut cab) = self.cab_texture_pool.lock() {
            cab.clear();
        }
        crate::mesh::prune_gradient_cache();
        let _ = self.descriptors.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_millis(50)),
        });
    }

    fn soft_trim_memory(&mut self) {
        self.texture_pool
            .evict_stale(4, 8, 64 * 1024 * 1024);
        self.offscreen_texture_pool
            .evict_stale(2, 12, 32 * 1024 * 1024);
        if self.offscreen_buffer_pool.available_len() > 4 {
            self.offscreen_buffer_pool.clear();
        }
        if let Ok(mut cab) = self.cab_texture_pool.lock() {
            cab.evict_to_budget(96, 24 * 1024 * 1024);
        }
        crate::mesh::prune_gradient_cache();
        let _ = self.descriptors.device.poll(wgpu::PollType::Poll);
    }

    fn memory_stats(&self) -> RenderMemoryStats {
        use std::sync::OnceLock;
        use std::sync::atomic::Ordering;
        static WANT_ALLOC_REPORT: OnceLock<bool> = OnceLock::new();
        let report = if *WANT_ALLOC_REPORT
            .get_or_init(|| std::env::var_os("AOQI_PERF_XRAY").is_some_and(|v| v != "0"))
        {
            self.descriptors.device.generate_allocator_report()
        } else {
            None
        };
        let cab_pooled = self.cab_texture_pool.lock().map(|c| c.len()).unwrap_or(0);
        RenderMemoryStats {
            live_textures: crate::LIVE_TEXTURES.load(Ordering::Relaxed),
            live_texture_bytes: crate::LIVE_TEXTURE_BYTES.load(Ordering::Relaxed),
            live_meshes: crate::LIVE_MESHES.load(Ordering::Relaxed),
            live_mesh_bytes: crate::LIVE_MESH_BYTES.load(Ordering::Relaxed),
            live_gradients: crate::LIVE_GRADIENTS.load(Ordering::Relaxed),
            pool_textures: (self.texture_pool.pooled_count()
                + self.offscreen_texture_pool.pooled_count()
                + cab_pooled) as u64,
            pool_buffers: self.offscreen_buffer_pool.available_len() as u64,
            created_empty_textures: crate::CREATED_EMPTY_TEXTURES.load(Ordering::Relaxed),
            created_bitmap_textures: crate::CREATED_BITMAP_TEXTURES.load(Ordering::Relaxed),
            created_static_textures: crate::CREATED_STATIC_TEXTURES.load(Ordering::Relaxed),
            gpu_alloc_bytes: report.as_ref().map_or(0, |r| r.total_allocated_bytes),
            gpu_reserved_bytes: report.as_ref().map_or(0, |r| r.total_reserved_bytes),
            gpu_alloc_count: report.as_ref().map_or(0, |r| r.allocations.len() as u64),
            gpu_block_count: report.as_ref().map_or(0, |r| r.blocks.len() as u64),
        }
    }

    #[instrument(level = "debug", skip_all)]
    fn update_texture(
        &mut self,
        handle: &BitmapHandle,
        bitmap: Bitmap<'_>,
        mut region: PixelRegion,
    ) -> Result<(), BitmapError> {
        if region.width() == 0 || region.height() == 0 {
            // Nothing to do. It's important to bail out now, as the
            // write_texture call panics when the source buffer is of zero size.
            return Ok(());
        }

        let texture = as_texture(handle);

        let mut bitmap = bitmap.to_rgba();
        if self.clamp_bitmap(&mut bitmap) {
            // If we're updating a resized texture, just redo the whole thing.
            // We can't trivially map pixel regions as we use a filter to resize.
            region = PixelRegion::for_whole_size(bitmap.width(), bitmap.height());
        }

        let extent = wgpu::Extent3d {
            width: region.width(),
            height: region.height(),
            depth_or_array_layers: 1,
        };

        self.active_frame.submit_direct(&self.descriptors);
        self.descriptors.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: region.x_min,
                    y: region.y_min,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            &bitmap.data()[(region.y_min * texture.texture.width() * 4) as usize
                ..(region.y_max * texture.texture.width() * 4) as usize],
            wgpu::TexelCopyBufferLayout {
                offset: (region.x_min * 4) as wgpu::BufferAddress,
                bytes_per_row: Some(4 * texture.texture.width()),
                rows_per_image: None,
            },
            extent,
        );

        Ok(())
    }

    #[instrument(level = "debug", skip_all)]
    fn render_offscreen(
        &mut self,
        handle: BitmapHandle,
        commands: CommandList,
        quality: StageQuality,
        bounds: PixelRegion,
    ) -> Option<Box<dyn SyncHandle>> {
        let texture = as_texture(&handle);

        let extent = wgpu::Extent3d {
            width: texture.texture.width(),
            height: texture.texture.height(),
            depth_or_array_layers: 1,
        };

        let mut target = TextureTarget {
            size: extent,
            texture: texture.texture.clone(),
            format: wgpu::TextureFormat::Rgba8Unorm,
            buffer: None,
        };

        let frame_output = target
            .get_next_texture()
            .expect("TextureTargetFrame.get_next_texture is infallible");

        let surface = Surface::new(
            &self.descriptors,
            quality,
            texture.texture.width(),
            texture.texture.height(),
            wgpu::TextureFormat::Rgba8Unorm,
        );
        surface.draw_commands_and_copy_to(
            frame_output.view(),
            RenderTargetMode::FreshWithTexture(target.get_texture()),
            &self.descriptors,
            &mut self.active_frame.staging_belt,
            &mut self.chunk_buffers,
            &mut self
                .profiler
                .scope("Offscreen commands", &mut self.active_frame.command_encoder),
            &self.meshes,
            commands,
            LayerRef::Current,
            &mut self.offscreen_texture_pool,
        );

        self.active_frame.maybe_flush(&self.descriptors);
        self.offscreen_texture_pool
            .evict_stale(3, 20, 48 * 1024 * 1024);
        Some(self.make_queue_sync_handle(target, None, handle, bounds))
    }

    fn is_filter_supported(&self, filter: &Filter) -> bool {
        matches!(
            filter,
            Filter::BlurFilter(_)
                | Filter::GlowFilter(_)
                | Filter::GradientGlowFilter(_)
                | Filter::DropShadowFilter(_)
                | Filter::ColorMatrixFilter(_)
                | Filter::ShaderFilter(_)
                | Filter::BevelFilter(_)
                | Filter::DisplacementMapFilter(_)
        )
    }

    fn is_offscreen_supported(&self) -> bool {
        true
    }

    fn apply_filter(
        &mut self,
        source: BitmapHandle,
        source_point: (u32, u32),
        source_size: (u32, u32),
        destination: BitmapHandle,
        dest_point: (i32, i32),
        filter: Filter,
    ) -> Option<Box<dyn SyncHandle>> {
        let source_texture = as_texture(&source);
        let dest_texture = as_texture(&destination);

        let copy_area = PixelRegion::for_whole_size(
            dest_texture.texture.width(),
            dest_texture.texture.height(),
        );

        let target = TextureTarget {
            size: wgpu::Extent3d {
                width: dest_texture.texture.width(),
                height: dest_texture.texture.height(),
                depth_or_array_layers: 1,
            },
            texture: dest_texture.texture.clone(),
            format: wgpu::TextureFormat::Rgba8Unorm,
            buffer: None,
        };

        let applied_filter = self.descriptors.filters.apply(
            &self.descriptors,
            &mut self.active_frame.command_encoder,
            &mut self.offscreen_texture_pool,
            &mut self.active_frame.staging_belt,
            FilterSource {
                texture: &source_texture.texture,
                view: Some(&source_texture.view),
                point: source_point,
                size: source_size,
            },
            filter,
        );

        let (dest_x, dest_y) = dest_point;

        let src_offset_x = dest_x.min(0).unsigned_abs();
        let src_offset_y = dest_y.min(0).unsigned_abs();

        let final_dest_x = dest_x.max(0) as u32;
        let final_dest_y = dest_y.max(0) as u32;

        let available_width = applied_filter.width().saturating_sub(src_offset_x);
        let available_height = applied_filter.height().saturating_sub(src_offset_y);
        let dest_available_width = dest_texture.texture.width().saturating_sub(final_dest_x);
        let dest_available_height = dest_texture.texture.height().saturating_sub(final_dest_y);

        let copy_width = available_width.min(dest_available_width);
        let copy_height = available_height.min(dest_available_height);

        if copy_width == 0 || copy_height == 0 {
            return None;
        }

        self.active_frame.command_encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: applied_filter.color_texture(),
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: src_offset_x,
                    y: src_offset_y,
                    z: 0,
                },
                aspect: Default::default(),
            },
            wgpu::TexelCopyTextureInfo {
                texture: &dest_texture.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: final_dest_x,
                    y: final_dest_y,
                    z: 0,
                },
                aspect: Default::default(),
            },
            wgpu::Extent3d {
                width: copy_width,
                height: copy_height,
                depth_or_array_layers: 1,
            },
        );

        self.active_frame.maybe_flush(&self.descriptors);
        Some(self.make_queue_sync_handle(target, None, destination, copy_area))
    }

    fn compile_pixelbender_shader(
        &mut self,
        shader: PixelBenderShader,
    ) -> Result<PixelBenderShaderHandle, BitmapError> {
        self.compile_pixelbender_shader_impl(shader)
    }

    fn run_pixelbender_shader(
        &mut self,
        shader: PixelBenderShaderHandle,
        arguments: &[PixelBenderShaderArgument],
        target: &PixelBenderTarget,
    ) -> Result<PixelBenderOutput, BitmapError> {
        let output_channels = shader
            .0
            .parsed_shader()
            .output_channels()
            .expect("No output parameter");

        // Always render into an RGBA texture, unused channels are stripped on readback.
        let texture_format = wgpu::TextureFormat::Rgba32Float;

        let target_handle = match target {
            PixelBenderTarget::Bitmap(handle) => handle.clone(),
            PixelBenderTarget::Bytes { width, height } => {
                let extent = wgpu::Extent3d {
                    width: *width,
                    height: *height,
                    depth_or_array_layers: 1,
                };
                // FIXME - cache this texture somehow. We might also want to consider using
                // a compute shader
                let texture_label = create_debug_label!("Temporary pixelbender output texture");
                let texture = self
                    .descriptors
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: texture_label.as_deref(),
                        size: extent,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: texture_format,
                        view_formats: &[texture_format],
                        usage: wgpu::TextureUsages::TEXTURE_BINDING
                            | wgpu::TextureUsages::COPY_DST
                            | wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::COPY_SRC,
                    });
                let byte_size = u64::from(*width) * u64::from(*height) * 16;
                crate::record_texture_alloc(byte_size);
                BitmapHandle(Arc::new(Texture {
                    view: texture.create_view(&Default::default()),
                    texture,
                    orig_width: (*width).max(1),
                    orig_height: (*height).max(1),
                    byte_size,
                    cab_pool: None,
                    repeating_linear: Default::default(),
                    repeating_nearest: Default::default(),
                    clamped_linear: Default::default(),
                    clamped_nearest: Default::default(),
                    copy_count: Cell::new(0),
                }))
            }
        };

        let target_texture = as_texture(&target_handle);

        let extent = wgpu::Extent3d {
            width: target_texture.texture.width(),
            height: target_texture.texture.height(),
            depth_or_array_layers: 1,
        };

        let copy_dimensions = BufferDimensions::new(
            target_texture.texture.width() as usize,
            target_texture.texture.height() as usize,
            target_texture.texture.format(),
        );
        let buffer_info = Some(TextureBufferInfo {
            buffer: MaybeOwnedBuffer::Borrowed(
                self.offscreen_buffer_pool
                    .take(&self.descriptors, copy_dimensions.clone()),
                copy_dimensions,
            ),
            copy_area: PixelRegion::for_whole_size(
                target_texture.texture.width(),
                target_texture.texture.height(),
            ),
        });

        let mut texture_target = TextureTarget {
            size: extent,
            texture: target_texture.texture.clone(),
            format: target_texture.texture.format(),
            buffer: buffer_info,
        };

        let frame_output = texture_target
            .get_next_texture()
            .expect("TextureTargetFrame.get_next_texture is infallible");

        run_pixelbender_shader_impl(
            &self.descriptors,
            shader,
            ShaderMode::ShaderJob,
            arguments,
            &target_texture.texture,
            &mut self.active_frame.command_encoder,
            Some(wgpu::RenderPassColorAttachment {
                view: frame_output.view(),
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            }),
            1,
            // When running a standalone shader, we always process the entire image
            &FilterSource::for_entire_texture(&target_texture.texture),
        )?;

        let index = Some(self.active_frame.submit_for_target(
            &self.descriptors,
            &texture_target,
            frame_output,
        ));

        let sync_handle = self.make_queue_sync_handle(
            texture_target,
            index,
            target_handle,
            PixelRegion::for_whole_size(extent.width, extent.height),
        );

        match target {
            PixelBenderTarget::Bitmap(_) => Ok(PixelBenderOutput::Bitmap(sync_handle)),
            PixelBenderTarget::Bytes { width, .. } => {
                let output = sync_handle.capture(
                    |raw_pixels, buffer_width| {
                        let width = *width as usize;
                        let out_stride = output_channels * size_of::<f32>();

                        if buffer_width as usize != width * out_stride {
                            let mut new_pixels = Vec::new();
                            for row in raw_pixels.chunks(buffer_width as usize) {
                                let actual_row = &row[0..(width * std::mem::size_of::<[f32; 4]>())];

                                for pixel in actual_row
                                    .as_chunks::<{ std::mem::size_of::<[f32; 4]>() }>()
                                    .0
                                {
                                    new_pixels.extend_from_slice(&pixel[0..out_stride]);
                                }
                            }

                            new_pixels
                        } else {
                            raw_pixels.to_vec()
                        }
                    },
                    &mut self.active_frame,
                );

                Ok(PixelBenderOutput::Bytes(output))
            }
        }
    }

    fn create_empty_texture(
        &mut self,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<BitmapHandle, BitmapError> {
        let width = width.get();
        let height = height.get();

        if width > self.descriptors.limits.max_texture_dimension_2d
            || height > self.descriptors.limits.max_texture_dimension_2d
        {
            return Err(BitmapError::TooLarge);
        }

        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };

        let pooled = self
            .cab_texture_pool
            .lock()
            .ok()
            .and_then(|mut pool| pool.pop(width, height));

        let (texture, view) = if let Some(pair) = pooled {
            crate::CAB_POOL_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            pair
        } else {
            let texture_label = create_debug_label!("Bitmap");
            let texture = self
                .descriptors
                .device
                .create_texture(&wgpu::TextureDescriptor {
                    label: texture_label.as_deref(),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
                    usage: wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_DST
                        | wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_SRC,
                });
            let view = texture.create_view(&Default::default());
            crate::CREATED_EMPTY_TEXTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::CAB_POOL_MISSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (texture, view)
        };
        let byte_size = u64::from(width) * u64::from(height) * 4;
        crate::record_texture_alloc(byte_size);
        Ok(BitmapHandle(Arc::new(Texture {
            view,
            texture,
            orig_width: width.max(1),
            orig_height: height.max(1),
            byte_size,
            cab_pool: Some(Arc::downgrade(&self.cab_texture_pool)),
            repeating_linear: Default::default(),
            repeating_nearest: Default::default(),
            clamped_linear: Default::default(),
            clamped_nearest: Default::default(),
            copy_count: Cell::new(0),
        })))
    }

    fn resolve_sync_handle(
        &mut self,
        handle: Box<dyn SyncHandle>,
        with_rgba: RgbaBufRead,
    ) -> Result<(), ruffle_render::error::Error> {
        let handle = Box::<dyn Any>::downcast::<QueueSyncHandle>(handle).unwrap();
        handle.capture(with_rgba, &mut self.active_frame);
        Ok(())
    }
}

pub async fn request_adapter_and_device(
    backend: wgpu::Backends,
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'static>>,
    power_preference: wgpu::PowerPreference,
) -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue), Error> {
    let adapter = instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference,
        compatible_surface: surface,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }).await
        .map_err(|_e| {
            let names = get_backend_names(backend);
            if names.is_empty() {
                "Ruffle requires hardware acceleration, but no compatible graphics device was found (no backend provided?)".to_string()
            } else if cfg!(target_vendor = "apple") {
                "Ruffle does not support OpenGL on macOS/iOS.".to_string()
            } else {
                format!("Ruffle requires hardware acceleration, but no compatible graphics device was found supporting {}", format_list(&names, "or"))
            }
        })?;

    let (device, queue) = request_device(&adapter).await?;
    Ok((adapter, device, queue))
}

// We try to request the highest limits we can get away with
async fn request_device(
    adapter: &wgpu::Adapter,
) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
    // We start off with the lowest limits we actually need - basically GL-ES 3.0
    let mut limits = wgpu::Limits::downlevel_webgl2_defaults();
    // Then we increase parts of it to the maximum supported by the adapter, to take advantage of
    // more powerful hardware or capabilities
    limits = limits.using_resolution(adapter.limits());
    limits = limits.using_alignment(adapter.limits());
    limits.max_uniform_buffer_binding_size = adapter.limits().max_uniform_buffer_binding_size;
    limits.max_storage_buffers_per_shader_stage =
        adapter.limits().max_storage_buffers_per_shader_stage;
    limits.max_storage_buffer_binding_size = adapter.limits().max_storage_buffer_binding_size;
    limits.max_inter_stage_shader_variables = adapter.limits().max_inter_stage_shader_variables;
    // This will be a default limit in a future wgpu version (down from 8).
    // It's required for some WebGL devices to be supported.
    limits.max_color_attachments = 4;

    let mut features = Default::default();

    let optional_features = wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
        | wgpu::Features::TEXTURE_COMPRESSION_BC
        | wgpu::Features::FLOAT32_FILTERABLE
        | GpuProfiler::ALL_WGPU_TIMER_FEATURES;

    features |= optional_features & adapter.features();

    adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: None,
            required_features: features,
            required_limits: limits,
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        })
        .await
}

/// Determines how we choose our frame buffer
#[derive(Clone)]
pub enum RenderTargetMode {
    // Construct a new frame buffer, clearng it with the provided color.
    // This is used when rendering to the actual display,
    // or when applying a filter. In both cases, we have a fixed background color,
    // and don't need to blend with anything else
    FreshWithColor(wgpu::Color),
    // Construct a new frame buffer, clearing ONLY the given scissor pixel rect to transparent.
    FreshWithScissorClear(PixelRegion),
    // Construct a new frame buffer, cleared with an existing texture.
    // we will blend with the previous contents of the texture.
    // This is used in `render_offscreen`, as we need to blend with the previous
    // contents of our `BitmapData` texture
    FreshWithTexture(wgpu::Texture),
    // Use the provided texture & pre-created view as our frame buffer, and clear it with the given color.
    ExistingWithColor(wgpu::Texture, wgpu::TextureView, wgpu::Color),
}

impl RenderTargetMode {
    pub fn color(&self) -> Option<wgpu::Color> {
        match self {
            RenderTargetMode::FreshWithColor(color) => Some(*color),
            RenderTargetMode::FreshWithScissorClear(_) => None,
            RenderTargetMode::FreshWithTexture(_) => None,
            RenderTargetMode::ExistingWithColor(_, _, color) => Some(*color),
        }
    }
}

pub struct ActiveFrame {
    pub staging_belt: wgpu::util::StagingBelt,
    pub command_encoder: wgpu::CommandEncoder,
    draws_since_flush: u32,
}

impl ActiveFrame {
    const MAX_DRAWS_PER_FLUSH: u32 = 256;

    pub fn new(descriptors: &Descriptors) -> Self {
        Self {
            command_encoder: descriptors
                .device
                .create_command_encoder(&Default::default()),
            staging_belt: wgpu::util::StagingBelt::new(descriptors.device.clone(), 1024 * 1024),
            draws_since_flush: 0,
        }
    }

    pub fn submit_for_target<T: RenderTarget>(
        &mut self,
        descriptors: &Descriptors,
        target: &T,
        frame: T::Frame,
    ) -> SubmissionIndex {
        self.draws_since_flush = 0;
        let t_fin = crate::perf_xray_timing_enabled().then(std::time::Instant::now);
        self.staging_belt.finish();
        let draw_encoder = std::mem::replace(
            &mut self.command_encoder,
            descriptors
                .device
                .create_command_encoder(&Default::default()),
        );
        let cmd_buf = draw_encoder.finish();
        if let Some(t) = t_fin {
            crate::SUBMIT_ENC_FINISH_US.fetch_add(
                t.elapsed().as_micros() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        let index = target.submit(&descriptors.device, &descriptors.queue, Some(cmd_buf), frame);
        self.staging_belt.recall();
        index
    }

    pub fn submit_direct(&mut self, descriptors: &Descriptors) -> SubmissionIndex {
        self.draws_since_flush = 0;
        self.staging_belt.finish();
        let draw_encoder = std::mem::replace(
            &mut self.command_encoder,
            descriptors
                .device
                .create_command_encoder(&Default::default()),
        );
        let index = descriptors.queue.submit(Some(draw_encoder.finish()));
        self.staging_belt.recall();
        index
    }

    pub fn maybe_flush(&mut self, descriptors: &Descriptors) {
        // [NA] This is kind of a hack.
        // If we do "too much" during one frame, the submission ends up being way too large and goes OutOfMemory.
        // What it is that we're OOMing on is likely buffers and temporary textures and such from render_offscreen
        // Hard to track that though... so let's just flush it out if we do more than X draws per frame
        self.draws_since_flush += 1;

        if self.draws_since_flush > Self::MAX_DRAWS_PER_FLUSH {
            self.submit_direct(descriptors);
        }
    }
}
