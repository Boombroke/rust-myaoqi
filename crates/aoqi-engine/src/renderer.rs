//! Offscreen `wgpu` Flash stage target (`StageTextureTarget`), PNG screenshot
//! capture, and low-spec resilient GPU adapter selection (`select_wgpu_descriptors`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Context};
use aoqi_protocol::{GraphicsBackendPref, StageQualityPref};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use ruffle_render::quality::StageQuality;
use ruffle_render_wgpu::backend::create_wgpu_instance;
use ruffle_render_wgpu::descriptors::Descriptors;
use ruffle_render_wgpu::target::{RenderTarget, RenderTargetFrame};
use ruffle_render_wgpu::utils::BufferDimensions;
use ruffle_render_wgpu::wgpu_profiler::GpuProfiler;
use winit::window::Window;

/// Maps [`StageQualityPref`] to Ruffle's native [`StageQuality`].
pub fn stage_quality_from_pref(pref: StageQualityPref) -> StageQuality {
    match pref {
        StageQualityPref::Low => StageQuality::Low,
        StageQualityPref::Medium => StageQuality::Medium,
        StageQualityPref::High => StageQuality::High,
        StageQualityPref::Best => StageQuality::Best,
    }
}

/// Frame handle produced by [`StageTextureTarget::get_next_texture`].
#[derive(Debug)]
pub struct StageTextureFrame {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl RenderTargetFrame for StageTextureFrame {
    fn into_view(self) -> wgpu::TextureView {
        self.view
    }

    fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    fn direct_render_target(&self) -> Option<(wgpu::Texture, wgpu::TextureView)> {
        Some((self.texture.clone(), self.view.clone()))
    }
}

/// `wgpu` render target owned by `WgpuRenderBackend<StageTextureTarget>`.
///
/// Renders the Flash stage into an `Rgba8Unorm` texture (`RENDER_ATTACHMENT |
/// TEXTURE_BINDING | COPY_SRC`) that `aoqi-client` binds straight into `egui`
/// over the shared GPU device, while tracking a monotonically increasing
/// `generation` counter on every resize/recreation.
#[derive(Debug)]
pub struct StageTextureTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    generation: Arc<AtomicU64>,
}

impl StageTextureTarget {
    /// Creates a new stage render target with an internal generation counter starting at 1.
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        Self::with_generation_counter(device, width, height, Arc::new(AtomicU64::new(0)))
    }

    /// Creates a new stage render target sharing an external generation counter
    /// (incremented immediately so reloads trigger `egui::TextureId` re-registration).
    pub fn with_generation_counter(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        generation: Arc<AtomicU64>,
    ) -> Self {
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let width = width.clamp(1, max_dim);
        let height = height.clamp(1, max_dim);
        let (texture, view) = create_stage_texture(device, width, height);
        generation.fetch_add(1, Ordering::Relaxed);
        Self {
            texture,
            view,
            width,
            height,
            generation,
        }
    }

    /// Returns a reference to the underlying `wgpu::Texture`.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Returns a reference to the `wgpu::TextureView` suitable for binding into `egui`.
    pub fn texture_view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Monotonically increasing generation counter incremented on creation and resize.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Copies the current stage texture to a staging buffer, unpads rows,
    /// unmultiplies premultiplied alpha, and encodes a lossless PNG byte buffer.
    pub fn capture_png(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> anyhow::Result<(u32, u32, Vec<u8>)> {
        let width = self.width;
        let height = self.height;
        let format = self.texture.format();
        let dims = BufferDimensions::new(width as usize, height as usize, format);

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("aoqi stage screenshot staging"),
            size: dims.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("aoqi stage screenshot encoder"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(dims.padded_bytes_per_row),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        let submission = queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|e| anyhow!("wgpu device poll failed during screenshot capture: {e:?}"))?;

        rx.recv()
            .context("screenshot buffer map channel closed")?
            .map_err(|e| anyhow!("failed to map screenshot staging buffer: {e:?}"))?;

        let mut rgba = Vec::with_capacity(dims.height * dims.unpadded_bytes_per_row);
        {
            let mapped = slice
                .get_mapped_range()
                .map_err(|e| anyhow!("failed to read mapped screenshot buffer: {e:?}"))?;
            for row in mapped.chunks(dims.padded_bytes_per_row as usize) {
                rgba.extend_from_slice(&row[..dims.unpadded_bytes_per_row]);
            }
        }
        staging.unmap();

        ruffle_render::utils::unmultiply_alpha_rgba(&mut rgba);

        let mut png_bytes = Vec::new();
        let encoder = PngEncoder::new(&mut png_bytes);
        encoder
            .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
            .context("failed to encode stage screenshot PNG")?;

        Ok((width, height, png_bytes))
    }
}

impl RenderTarget for StageTextureTarget {
    type Frame = StageTextureFrame;

    fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let width = width.clamp(1, max_dim);
        let height = height.clamp(1, max_dim);
        if width == self.width && height == self.height {
            return;
        }
        let (texture, view) = create_stage_texture(device, width, height);
        self.texture = texture;
        self.view = view;
        self.width = width;
        self.height = height;
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn format(&self) -> wgpu::TextureFormat {
        wgpu::TextureFormat::Rgba8Unorm
    }

    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn get_next_texture(&mut self) -> Option<Self::Frame> {
        Some(StageTextureFrame {
            texture: self.texture.clone(),
            view: self.view.clone(),
        })
    }

    fn submit<I: IntoIterator<Item = wgpu::CommandBuffer>>(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        command_buffers: I,
        _frame: Self::Frame,
    ) -> wgpu::SubmissionIndex {
        let index = queue.submit(command_buffers);
        // Reclaim completed StagingBelt & transient DX12/Vulkan buffers every frame so
        // GPU/RAM usage stays flat instead of accumulating across frames.
        let t_poll = ruffle_render_wgpu::perf_xray_timing_enabled().then(std::time::Instant::now);
        let _ = device.poll(wgpu::PollType::Poll);
        if let Some(t) = t_poll {
            ruffle_render_wgpu::record_submit_poll_us(t.elapsed().as_micros() as u64);
        }
        index
    }
}

fn create_stage_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("aoqi flash stage texture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

/// Low-spec GPU initialization planner encapsulating graphics backend fallback
/// ordering and adapter power/memory preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LowSpecGpuInit {
    pub backend_pref: GraphicsBackendPref,
    pub low_power: bool,
}

impl LowSpecGpuInit {
    pub fn new(backend_pref: GraphicsBackendPref, low_power: bool) -> Self {
        Self {
            backend_pref,
            low_power,
        }
    }

    /// Computes the ordered `(wgpu::Backends, force_fallback_adapter)` probe list.
    pub fn candidate_backends(self) -> Vec<(wgpu::Backends, bool)> {
        match self.backend_pref {
            // Live benchmarked on Windows: Vulkan uses 4-5 GB less RAM and 2.5x higher FPS
            // than DX12 on Aoqi's 400+ SWF workload, while DX12/GL/WARP remain seamless fallbacks.
            GraphicsBackendPref::Auto => vec![
                (wgpu::Backends::VULKAN, false),
                (wgpu::Backends::DX12, false),
                (wgpu::Backends::GL, false),
                (wgpu::Backends::VULKAN, true),
                (wgpu::Backends::DX12, true),
                (wgpu::Backends::all(), true),
            ],
            GraphicsBackendPref::Dx12 => vec![
                (wgpu::Backends::DX12, false),
                (wgpu::Backends::VULKAN, false),
                (wgpu::Backends::GL, false),
                (wgpu::Backends::DX12, true),
                (wgpu::Backends::all(), true),
            ],
            GraphicsBackendPref::Vulkan => vec![
                (wgpu::Backends::VULKAN, false),
                (wgpu::Backends::DX12, false),
                (wgpu::Backends::GL, false),
                (wgpu::Backends::VULKAN, true),
                (wgpu::Backends::DX12, true),
            ],
            GraphicsBackendPref::OpenGl => vec![
                (wgpu::Backends::GL, false),
                (wgpu::Backends::DX12, false),
                (wgpu::Backends::VULKAN, false),
                (wgpu::Backends::DX12, true),
            ],
            GraphicsBackendPref::Software => vec![
                (wgpu::Backends::DX12, true),
                (wgpu::Backends::VULKAN, true),
                (wgpu::Backends::all(), true),
                (wgpu::Backends::all(), false),
            ],
        }
    }

    /// Returns the `wgpu::PowerPreference` matching `self.low_power`.
    pub fn power_preference(self) -> wgpu::PowerPreference {
        if self.low_power {
            wgpu::PowerPreference::LowPower
        } else {
            wgpu::PowerPreference::HighPerformance
        }
    }

    /// Executes resilient wgpu initialization using [`select_wgpu_descriptors`].
    pub fn init(
        self,
        window: Option<Arc<Window>>,
    ) -> anyhow::Result<(Arc<Descriptors>, Option<wgpu::Surface<'static>>, String, String)> {
        select_wgpu_descriptors(self.backend_pref, self.low_power, window)
    }
}

/// Initializes a shared `ruffle_render_wgpu::descriptors::Descriptors` (and optional
/// window `wgpu::Surface<'static>`) respecting [`GraphicsBackendPref`] and `low_power`,
/// gracefully falling back across DX12 / Vulkan / OpenGL / WARP software adapters so
/// even low-spec or legacy GPUs launch reliably.
///
/// Returns `(descriptors, surface, adapter_name, backend_name)`.
pub fn select_wgpu_descriptors(
    pref: GraphicsBackendPref,
    low_power: bool,
    window: Option<Arc<Window>>,
) -> anyhow::Result<(Arc<Descriptors>, Option<wgpu::Surface<'static>>, String, String)> {
    let plan = LowSpecGpuInit::new(pref, low_power);
    let power_preference = plan.power_preference();
    let mut errors = Vec::new();

    for (backends, force_fallback) in plan.candidate_backends() {
        let display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>> = window
            .as_ref()
            .map(|w| Box::new(Arc::clone(w)) as Box<dyn wgpu::wgt::WgpuHasDisplayHandle>);

        let instance =
            create_wgpu_instance(backends, wgpu::BackendOptions::default(), display);

        let surface = match window.as_ref() {
            Some(win) => match instance.create_surface(Arc::clone(win)) {
                Ok(surface) => Some(surface),
                Err(err) => {
                    errors.push(format!(
                        "{backends:?}(fallback={force_fallback}) surface error: {err}"
                    ));
                    continue;
                }
            },
            None => None,
        };

        let adapter_res = futures::executor::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference,
                compatible_surface: surface.as_ref(),
                force_fallback_adapter: force_fallback,
                apply_limit_buckets: false,
            },
        ));

        let adapter = match adapter_res {
            Ok(adapter) => adapter,
            Err(err) => {
                errors.push(format!(
                    "{backends:?}(fallback={force_fallback}) adapter error: {err}"
                ));
                continue;
            }
        };

        let device_res = futures::executor::block_on(request_ruffle_device(&adapter, low_power));
        let (device, queue) = match device_res {
            Ok(pair) => pair,
            Err(err) => {
                errors.push(format!(
                    "{backends:?}(fallback={force_fallback}) device error: {err}"
                ));
                continue;
            }
        };

        let info = adapter.get_info();
        let adapter_name = if info.name.trim().is_empty() {
            format!("{:?} Adapter", info.device_type)
        } else {
            info.name.clone()
        };
        let backend_name = if force_fallback || info.device_type == wgpu::DeviceType::Cpu {
            format!("{} (Software)", info.backend.to_str())
        } else {
            info.backend.to_str().to_owned()
        };

        let descriptors = Arc::new(Descriptors::new(instance, adapter, device, queue));
        return Ok((descriptors, surface, adapter_name, backend_name));
    }

    Err(anyhow!(
        "failed to initialize any compatible wgpu graphics adapter ({pref:?}): {}",
        errors.join("; ")
    ))
}

async fn request_ruffle_device(
    adapter: &wgpu::Adapter,
    low_power: bool,
) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
    let mut limits = wgpu::Limits::downlevel_webgl2_defaults();
    limits = limits.using_resolution(adapter.limits());
    limits = limits.using_alignment(adapter.limits());
    limits.max_uniform_buffer_binding_size = adapter.limits().max_uniform_buffer_binding_size;
    limits.max_storage_buffers_per_shader_stage =
        adapter.limits().max_storage_buffers_per_shader_stage;
    limits.max_storage_buffer_binding_size = adapter.limits().max_storage_buffer_binding_size;
    limits.max_inter_stage_shader_variables = adapter.limits().max_inter_stage_shader_variables;
    limits.max_color_attachments = 4;

    let optional_features = wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
        | wgpu::Features::TEXTURE_COMPRESSION_BC
        | wgpu::Features::FLOAT32_FILTERABLE
        | GpuProfiler::ALL_WGPU_TIMER_FEATURES;
    let features = optional_features & adapter.features();

    // Use compact manual sub-allocation blocks (4–16 MB on iGPU, 8–32 MB on dGPU) so
    // transient Flash textures never force 256 MB Vulkan/DX12 slabs and empty blocks
    // can be returned promptly to Windows.
    let memory_hints = if low_power {
        wgpu::MemoryHints::Manual {
            suballocated_device_memory_block_size: (4 * 1024 * 1024)..(16 * 1024 * 1024),
        }
    } else {
        wgpu::MemoryHints::Manual {
            suballocated_device_memory_block_size: (8 * 1024 * 1024)..(32 * 1024 * 1024),
        }
    };

    adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("aoqi-engine wgpu device"),
            required_features: features,
            required_limits: limits,
            memory_hints,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_spec_gpu_init_orders_backends_and_power_preference() {
        let auto_low = LowSpecGpuInit::new(GraphicsBackendPref::Auto, true);
        assert_eq!(auto_low.power_preference(), wgpu::PowerPreference::LowPower);
        let auto_list = auto_low.candidate_backends();
        assert_eq!(auto_list[0], (wgpu::Backends::VULKAN, false));
        assert!(auto_list.iter().any(|&(_, fallback)| fallback));

        let sw = LowSpecGpuInit::new(GraphicsBackendPref::Software, false);
        assert_eq!(sw.power_preference(), wgpu::PowerPreference::HighPerformance);
        assert!(sw.candidate_backends()[0].1);

        let gl = LowSpecGpuInit::new(GraphicsBackendPref::OpenGl, true);
        assert_eq!(gl.candidate_backends()[0], (wgpu::Backends::GL, false));
    }

    #[test]
    fn stage_quality_pref_maps_to_ruffle_stage_quality() {
        assert_eq!(stage_quality_from_pref(StageQualityPref::Low), StageQuality::Low);
        assert_eq!(
            stage_quality_from_pref(StageQualityPref::Medium),
            StageQuality::Medium
        );
        assert_eq!(
            stage_quality_from_pref(StageQualityPref::High),
            StageQuality::High
        );
        assert_eq!(
            stage_quality_from_pref(StageQualityPref::Best),
            StageQuality::Best
        );
    }

    #[test]
    fn offscreen_wgpu_stage_texture_target_resizes_and_captures_valid_png() {
        // Exercise real wgpu descriptor selection (software fallback works even on headless/CI Windows).
        let (descriptors, surface, adapter_name, backend_name) =
            select_wgpu_descriptors(GraphicsBackendPref::Software, true, None)
                .expect("software/hardware wgpu adapter should initialize");
        assert!(surface.is_none());
        assert!(!adapter_name.is_empty());
        assert!(!backend_name.is_empty());

        let mut target = StageTextureTarget::new(&descriptors.device, 64, 48);
        let gen1 = target.generation();
        assert_eq!(gen1, 1);
        assert_eq!(target.width(), 64);
        assert_eq!(target.height(), 48);

        // Resizing to the same size does not bump generation.
        target.resize(&descriptors.device, 64, 48);
        assert_eq!(target.generation(), gen1);

        // Resizing to a new size recreates texture and bumps generation.
        target.resize(&descriptors.device, 128, 96);
        assert_eq!(target.generation(), gen1 + 1);
        assert_eq!(target.width(), 128);
        assert_eq!(target.height(), 96);

        // Clear the texture via a render pass and verify PNG capture output.
        let mut encoder = descriptors
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("test clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target.texture_view(),
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.2,
                            g: 0.4,
                            b: 0.8,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                ..Default::default()
            });
        }
        descriptors.queue.submit(Some(encoder.finish()));

        let (w, h, png) = target
            .capture_png(&descriptors.device, &descriptors.queue)
            .expect("PNG screenshot capture should succeed");
        assert_eq!((w, h), (128, 96));
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() > 64);
    }
}
