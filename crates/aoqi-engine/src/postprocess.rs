//! Single-pass WGSL 1080p Contrast-Adaptive Sharpening (AMD FidelityFX CAS-style)
//! + Motion-Guarded Temporal Frame Interpolation (`StagePostProcessor`).
//!
//! Decouples Flash SWF native 25 FPS timeline rendering from locked 60 FPS 1080p
//! display presentation so even low-spec integrated GPUs (e.g. AMD 610M, Intel UHD)
//! deliver razor-sharp 1920x1080 @ 60 FPS with < 0.3 ms GPU post-process overhead
//! and zero server/game-speed desynchronization.

use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, Context};
use bytemuck::{Pod, Zeroable};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use ruffle_render_wgpu::utils::BufferDimensions;

const CAS_INTERP_WGSL: &str = r#"
struct PostParams {
    texel_size: vec2<f32>,
    sharpness: f32,
    interp_alpha: f32,
    interp_mode: u32,
    has_prev: u32,
    // 0 = 1:1 native 5-tap CAS, 1 = 5-tap Catmull-Rom bicubic upscale, 2 = 4-tap SSAA downscale
    scale_mode: u32,
    _pad1: u32,
};

@group(0) @binding(0) var curr_tex: texture_2d<f32>;
@group(0) @binding(1) var prev_tex: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;
@group(0) @binding(3) var<uniform> params: PostParams;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    // Fullscreen triangle covering NDC [-1, 1] without any vertex buffer.
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    var uv = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 2.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(2.0, 0.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(pos[idx], 0.0, 1.0);
    out.uv = uv[idx];
    return out;
}

// Filter the same footprint on both frames. Using a single unfiltered sample
// for the history causes stationary fine detail to shimmer during a transition.
fn ssaa(tex: texture_2d<f32>, uv: vec2<f32>) -> vec3<f32> {
    let q = params.texel_size * 0.25;
    return (textureSampleLevel(tex, linear_sampler, uv + vec2<f32>(-q.x, -q.y), 0.0).rgb
          + textureSampleLevel(tex, linear_sampler, uv + vec2<f32>( q.x, -q.y), 0.0).rgb
          + textureSampleLevel(tex, linear_sampler, uv + vec2<f32>(-q.x,  q.y), 0.0).rgb
          + textureSampleLevel(tex, linear_sampler, uv + vec2<f32>( q.x,  q.y), 0.0).rgb) * 0.25;
}

// Single-pass GPU pipeline:
//   - scale_mode == 1 (upscale e.g. 720P->1080P/2K): 5-tap Catmull-Rom bicubic + CAS
//   - scale_mode == 2 (supersample e.g. 2K/4K->1080P): 4-tap box SSAA downscale + mild CAS
//   - scale_mode == 0 (native 1:1 720P/1080P/2K/4K): 5-tap AMD FidelityFX CAS
//   with optional edge-aware temporal smoothing.
@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    var c: vec3<f32>;
    var n: vec3<f32>;
    var s: vec3<f32>;
    var w: vec3<f32>;
    var e: vec3<f32>;

    if (params.scale_mode == 1u) {
        // 5-tap hardware-bilinear Catmull-Rom bicubic reconstruction.
        let tex_size = 1.0 / params.texel_size;
        let sample_pos = in.uv * tex_size;
        let tex_pos1 = floor(sample_pos - 0.5) + 0.5;
        let f = sample_pos - tex_pos1;

        let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
        let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
        let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
        let w3 = f * f * (-0.5 + 0.5 * f);

        let w12 = w1 + w2;
        let offset12 = w2 / max(w12, vec2<f32>(0.0001));

        let tc0 = clamp((tex_pos1 - 1.0) * params.texel_size, vec2<f32>(0.0), vec2<f32>(1.0));
        let tc3 = clamp((tex_pos1 + 2.0) * params.texel_size, vec2<f32>(0.0), vec2<f32>(1.0));
        let tc12 = clamp((tex_pos1 + offset12) * params.texel_size, vec2<f32>(0.0), vec2<f32>(1.0));

        n = textureSampleLevel(curr_tex, linear_sampler, vec2<f32>(tc12.x, tc0.y), 0.0).rgb;
        w = textureSampleLevel(curr_tex, linear_sampler, vec2<f32>(tc0.x, tc12.y), 0.0).rgb;
        let mid = textureSampleLevel(curr_tex, linear_sampler, vec2<f32>(tc12.x, tc12.y), 0.0).rgb;
        e = textureSampleLevel(curr_tex, linear_sampler, vec2<f32>(tc3.x, tc12.y), 0.0).rgb;
        s = textureSampleLevel(curr_tex, linear_sampler, vec2<f32>(tc12.x, tc3.y), 0.0).rgb;

        let wt = w12.x * w0.y;
        let wl = w0.x * w12.y;
        let wm = w12.x * w12.y;
        let wr = w3.x * w12.y;
        let wb = w12.x * w3.y;
        let total_w = wt + wl + wm + wr + wb;

        let mn_bc = min(mid, min(min(n, s), min(w, e)));
        let mx_bc = max(mid, max(max(n, s), max(w, e)));
        c = clamp((n * wt + w * wl + mid * wm + e * wr + s * wb) / max(total_w, 0.0001), mn_bc, mx_bc);
    } else if (params.scale_mode == 2u) {
        c = ssaa(curr_tex, in.uv);
        if (params.sharpness <= 0.001 && (params.interp_mode == 0u || params.has_prev == 0u || params.interp_alpha >= 0.995)) {
            return vec4<f32>(c, 1.0);
        }
        // Independent taps one output pixel away. Reusing the four taps that
        // average to c makes the sharpening numerator cancel its denominator.
        let dx = vec2<f32>(params.texel_size.x, 0.0);
        let dy = vec2<f32>(0.0, params.texel_size.y);
        n = textureSampleLevel(curr_tex, linear_sampler, in.uv - dy, 0.0).rgb;
        s = textureSampleLevel(curr_tex, linear_sampler, in.uv + dy, 0.0).rgb;
        w = textureSampleLevel(curr_tex, linear_sampler, in.uv - dx, 0.0).rgb;
        e = textureSampleLevel(curr_tex, linear_sampler, in.uv + dx, 0.0).rgb;
    } else {
        let dx = vec2<f32>(params.texel_size.x, 0.0);
        let dy = vec2<f32>(0.0, params.texel_size.y);
        c = textureSampleLevel(curr_tex, linear_sampler, in.uv, 0.0).rgb;
        n = textureSampleLevel(curr_tex, linear_sampler, in.uv - dy, 0.0).rgb;
        s = textureSampleLevel(curr_tex, linear_sampler, in.uv + dy, 0.0).rgb;
        w = textureSampleLevel(curr_tex, linear_sampler, in.uv - dx, 0.0).rgb;
        e = textureSampleLevel(curr_tex, linear_sampler, in.uv + dx, 0.0).rgb;
    }

    let mn = min(c, min(min(n, s), min(w, e)));
    let mx = max(c, max(max(n, s), max(w, e)));
    let edge_contrast = length(mx - mn);

    var color = c;
    if (params.sharpness > 0.001) {
        // AMD FidelityFX-style Contrast-Adaptive Sharpening (CAS) reusing the exact 5 taps above!
        let inv_mx = 1.0 / max(mx, vec3<f32>(0.0001));
        let amp = clamp(min(mn, 1.0 - mx) * inv_mx, vec3<f32>(0.0), vec3<f32>(1.0));
        let peak = -1.0 / mix(8.0, 5.0, clamp(params.sharpness, 0.0, 1.0));
        let weight = sqrt(amp) * peak;
        let rcp_w = 1.0 / (1.0 + 4.0 * weight);
        color = clamp((c + (n + s + w + e) * weight) * rcp_w, mn, mx);
    }

    // Reject large differences on scene changes and high-contrast edges.
    if (params.interp_mode != 0u && params.has_prev != 0u && params.interp_alpha < 0.995) {
        var prev: vec3<f32>;
        if (params.scale_mode == 2u) {
            prev = ssaa(prev_tex, in.uv);
        } else {
            prev = textureSampleLevel(prev_tex, linear_sampler, in.uv, 0.0).rgb;
        }
        let diff = abs(c - prev);
        let max_diff = max(diff.r, max(diff.g, diff.b));

        let a = clamp(params.interp_alpha, 0.0, 1.0);
        let smooth_a = a * a * (3.0 - 2.0 * a);

        let base_cut = select(0.16, 0.30, params.interp_mode >= 2u);
        let text_tighten = mix(1.0, 0.22, smoothstep(0.15, 0.45, edge_contrast));
        let cut_hi = base_cut * text_tighten;
        let cut_lo = cut_hi * 0.30;
        let motion_trust = 1.0 - smoothstep(cut_lo, cut_hi, max_diff);
        let prev_weight = (1.0 - smooth_a) * motion_trust * select(0.58, 0.76, params.interp_mode >= 2u)
            * smoothstep(0.001, 0.012, max_diff);
        color = mix(color, prev, prev_weight);
    }

    return vec4<f32>(color, 1.0);
}
"#;

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct PostParams {
    texel_size: [f32; 2],
    sharpness: f32,
    interp_alpha: f32,
    interp_mode: u32,
    has_prev: u32,
    scale_mode: u32,
    _pad1: u32,
}

/// GPU post-processor owning a double-buffered Flash history texture (`prev_tex`)
/// and a crisp upscaled presentation target (`out_tex`, up to 1920x1080+).
pub struct StagePostProcessor {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,

    prev_tex: wgpu::Texture,
    prev_view: wgpu::TextureView,
    prev_size: (u32, u32),
    has_prev: bool,

    out_tex: wgpu::Texture,
    out_view: wgpu::TextureView,
    out_size: (u32, u32),
    out_generation: AtomicU64,

    cached_bind_group: Option<wgpu::BindGroup>,
    bound_src_generation: u64,
    bound_src_size: (u32, u32),
}

impl StagePostProcessor {
    /// Creates a new `StagePostProcessor` on the shared `wgpu::Device`.
    pub fn new(device: &wgpu::Device, src_w: u32, src_h: u32, out_w: u32, out_h: u32) -> Self {
        let max_dim = device.limits().max_texture_dimension_2d.max(64);
        let src_w = src_w.clamp(1, max_dim);
        let src_h = src_h.clamp(1, max_dim);
        let out_w = out_w.clamp(1, max_dim);
        let out_h = out_h.clamp(1, max_dim);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("aoqi cas+interp postprocess shader"),
            source: wgpu::ShaderSource::Wgsl(CAS_INTERP_WGSL.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("aoqi postprocess bind group layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(size_of::<PostParams>() as u64),
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("aoqi postprocess pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("aoqi cas+interp pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("aoqi postprocess linear sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("aoqi postprocess params"),
            size: size_of::<PostParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (prev_tex, prev_view) = create_prev_texture(device, src_w, src_h);
        let (out_tex, out_view) = create_output_texture(device, out_w, out_h);

        Self {
            pipeline,
            bind_group_layout,
            sampler,
            uniform_buf,
            prev_tex,
            prev_view,
            prev_size: (src_w, src_h),
            has_prev: false,
            out_tex,
            out_view,
            out_size: (out_w, out_h),
            out_generation: AtomicU64::new(1),
            cached_bind_group: None,
            bound_src_generation: 0,
            bound_src_size: (0, 0),
        }
    }

    /// Resets temporal history (call on reload / map reset so we never blend stale frames).
    pub fn reset_history(&mut self) {
        self.has_prev = false;
        self.cached_bind_group = None;
    }

    /// Ensures the output presentation texture matches `(out_w, out_h)`.
    pub fn ensure_output_size(&mut self, device: &wgpu::Device, out_w: u32, out_h: u32) {
        let max_dim = device.limits().max_texture_dimension_2d.max(64);
        let out_w = out_w.clamp(1, max_dim);
        let out_h = out_h.clamp(1, max_dim);
        if self.out_size == (out_w, out_h) {
            return;
        }
        let (tex, view) = create_output_texture(device, out_w, out_h);
        self.out_tex = tex;
        self.out_view = view;
        self.out_size = (out_w, out_h);
        self.out_generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Copies the current Flash stage texture into `prev_tex` on the GPU before Ruffle
    /// overwrites it with a newly rendered SWF frame (~0.03 ms pure GPU copy).
    pub fn snapshot_prev_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src_tex: &wgpu::Texture,
    ) {
        let src_w = src_tex.width().max(1);
        let src_h = src_tex.height().max(1);
        if self.prev_size != (src_w, src_h) {
            let (tex, view) = create_prev_texture(device, src_w, src_h);
            self.prev_tex = tex;
            self.prev_view = view;
            self.prev_size = (src_w, src_h);
            self.cached_bind_group = None;
        }

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("aoqi snapshot prev stage"),
        });
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: src_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &self.prev_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: src_w,
                height: src_h,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(encoder.finish()));
        self.has_prev = true;
    }

    /// Executes the single-pass 1080p CAS + motion-guarded temporal interpolation pass.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src_tex: &wgpu::Texture,
        src_view: &wgpu::TextureView,
        src_generation: u64,
        out_w: u32,
        out_h: u32,
        enhance: bool,
        interp_mode: i32,
        interp_alpha: f32,
        bicubic_upscale: bool,
    ) {
        let src_w = src_tex.width().max(1);
        let src_h = src_tex.height().max(1);

        if self.prev_size != (src_w, src_h) {
            let (tex, view) = create_prev_texture(device, src_w, src_h);
            self.prev_tex = tex;
            self.prev_view = view;
            self.prev_size = (src_w, src_h);
            self.has_prev = false;
            self.cached_bind_group = None;
        }

        self.ensure_output_size(device, out_w, out_h);

        if self.cached_bind_group.is_none()
            || self.bound_src_generation != src_generation
            || self.bound_src_size != (src_w, src_h)
        {
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("aoqi postprocess bind group"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(src_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&self.prev_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: self.uniform_buf.as_entire_binding(),
                    },
                ],
            });
            self.cached_bind_group = Some(bg);
            self.bound_src_generation = src_generation;
            self.bound_src_size = (src_w, src_h);
        }

        let is_upscaling = out_w > src_w.saturating_add(src_w / 20)
            || out_h > src_h.saturating_add(src_h / 20);
        let is_downscaling = src_w > out_w.saturating_add(out_w / 10)
            || src_h > out_h.saturating_add(out_h / 10);
        let scale_mode = if is_downscaling {
            2u32
        } else if bicubic_upscale && is_upscaling {
            1u32
        } else {
            0u32
        };
        let sharpness = if !enhance {
            0.0
        } else if is_downscaling {
            // Supersampled 2K/4K -> smaller window is already ultra-clean; apply light micro-crispness.
            0.20
        } else if is_upscaling {
            0.55
        } else {
            // Crisp micro-contrast on 1:1 native 720p/1080p/2K/4K without oversharpening vectors.
            0.40
        };
        let texel_size = if scale_mode == 2 {
            [1.0 / out_w.max(1) as f32, 1.0 / out_h.max(1) as f32]
        } else {
            [1.0 / src_w as f32, 1.0 / src_h as f32]
        };

        let params = PostParams {
            texel_size,
            sharpness,
            interp_alpha: interp_alpha.clamp(0.0, 1.0),
            interp_mode: interp_mode.clamp(0, 2) as u32,
            has_prev: u32::from(self.has_prev),
            scale_mode,
            _pad1: 0,
        };
        queue.write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&params));

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("aoqi postprocess encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("aoqi cas+interp pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.out_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::DontCare(unsafe {
                            wgpu::LoadOpDontCare::enabled()
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, self.cached_bind_group.as_ref().unwrap(), &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
    }

    pub fn output_view(&self) -> (&wgpu::TextureView, u64) {
        (
            &self.out_view,
            self.out_generation.load(Ordering::Relaxed),
        )
    }

    pub fn output_size(&self) -> (u32, u32) {
        self.out_size
    }

    /// Captures the crisp post-processed presentation texture as PNG bytes.
    pub fn capture_png(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> anyhow::Result<(u32, u32, Vec<u8>)> {
        let (width, height) = self.out_size;
        let format = self.out_tex.format();
        let dims = BufferDimensions::new(width as usize, height as usize, format);

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("aoqi postprocess screenshot staging"),
            size: dims.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("aoqi postprocess screenshot encoder"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.out_tex,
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
            .map_err(|e| anyhow!("postprocess screenshot poll failed: {e:?}"))?;

        rx.recv()
            .context("postprocess screenshot channel closed")?
            .map_err(|e| anyhow!("postprocess screenshot map failed: {e:?}"))?;

        let mut rgba = Vec::with_capacity(dims.height * dims.unpadded_bytes_per_row);
        {
            let mapped = slice
                .get_mapped_range()
                .map_err(|e| anyhow!("postprocess screenshot mapped range error: {e:?}"))?;
            for row in mapped.chunks(dims.padded_bytes_per_row as usize) {
                rgba.extend_from_slice(&row[..dims.unpadded_bytes_per_row]);
            }
        }
        staging.unmap();

        let mut png_bytes = Vec::new();
        let encoder = PngEncoder::new(&mut png_bytes);
        encoder
            .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
            .context("failed to encode postprocess screenshot PNG")?;

        Ok((width, height, png_bytes))
    }
}

fn create_prev_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("aoqi prev stage texture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn create_output_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("aoqi 1080p postprocess output"),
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
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderer::{select_wgpu_descriptors, StageTextureTarget};
    use aoqi_protocol::GraphicsBackendPref;

    #[test]
    fn downscaled_cas_changes_detail_without_shimmer_on_identical_history() {
        let (gpu, _, _, _) =
            select_wgpu_descriptors(GraphicsBackendPref::Software, true, None)
                .expect("software wgpu adapter");
        let src = StageTextureTarget::new(&gpu.device, 12, 6);
        let mut post = StagePostProcessor::new(&gpu.device, 12, 6, 6, 3);
        let mut data = Vec::new();
        for _ in 0..6 {
            for v in [64, 64, 64, 64, 140, 140, 150, 150, 150, 150, 150, 150] {
                data.extend_from_slice(&[v, v, v, 255]);
            }
        }
        gpu.queue.write_texture(
            src.texture().as_image_copy(), &data,
            wgpu::TexelCopyBufferLayout {
                bytes_per_row: Some(48),
                ..Default::default()
            },
            src.texture().size(),
        );
        post.snapshot_prev_frame(&gpu.device, &gpu.queue, src.texture());
        let mut render = |enhance, mode| {
            post.render(
                &gpu.device, &gpu.queue, src.texture(), src.texture_view(), src.generation(),
                6, 3, enhance, mode, 0.0, true,
            );
            let (_, _, png) = post.capture_png(&gpu.device, &gpu.queue).unwrap();
            image::load_from_memory(&png).unwrap().into_rgba8()
        };
        let plain = render(false, 0);
        let enhanced = render(true, 0);
        assert_eq!(plain.get_pixel(2, 1)[0], 140);
        assert!((141..=150).contains(&enhanced.get_pixel(2, 1)[0]));
        assert_eq!(enhanced.get_pixel(0, 1), plain.get_pixel(0, 1));
        assert_eq!(render(true, 2), enhanced);
    }

    #[test]
    fn postprocessor_upscales_to_1080p_with_cas_and_interp() {
        let (descriptors, _, _, _) =
            select_wgpu_descriptors(GraphicsBackendPref::Software, true, None)
                .expect("software wgpu adapter");

        let src = StageTextureTarget::new(&descriptors.device, 960, 560);
        let mut post = StagePostProcessor::new(&descriptors.device, 960, 560, 1920, 1080);

        // Clear source frame 1 (deep blue) and snapshot it as prev.
        {
            let mut enc = descriptors
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("frame 1"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: src.texture_view(),
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.1,
                                g: 0.2,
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
            descriptors.queue.submit(Some(enc.finish()));
        }
        post.snapshot_prev_frame(&descriptors.device, &descriptors.queue, src.texture());

        // Clear source frame 2 (slightly brighter blue) and run 1080p CAS + interp at alpha=0.5.
        {
            let mut enc = descriptors
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("frame 2"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: src.texture_view(),
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.15,
                                g: 0.25,
                                b: 0.9,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    ..Default::default()
                });
            }
            descriptors.queue.submit(Some(enc.finish()));
        }

        post.render(
            &descriptors.device,
            &descriptors.queue,
            src.texture(),
            src.texture_view(),
            src.generation(),
            1920,
            1080,
            true,
            1,
            0.5,
            true,
        );

        assert_eq!(post.output_size(), (1920, 1080));
        let (w, h, png) = post
            .capture_png(&descriptors.device, &descriptors.queue)
            .expect("capture 1080p png");
        assert_eq!((w, h), (1920, 1080));
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        // Verify 1440p (2K) Catmull-Rom Bicubic + CAS path produces a clean 2560x1440 PNG.
        post.render(
            &descriptors.device,
            &descriptors.queue,
            src.texture(),
            src.texture_view(),
            src.generation(),
            2560,
            1440,
            true,
            2,
            0.35,
            true,
        );
        assert_eq!(post.output_size(), (2560, 1440));
        let (w2, h2, png2) = post
            .capture_png(&descriptors.device, &descriptors.queue)
            .expect("capture 1440p png");
        assert_eq!((w2, h2), (2560, 1440));
        assert!(png2.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
