use crate::buffer_builder::BufferBuilder;
use crate::filters::{FilterVertex, FilterVertexWithBlur, Filters};
use crate::layouts::BindLayouts;
use crate::shaders::Shaders;
use crate::{BitmapSamplers, Pipelines, PosColorVertex, PosUvVertex, PosVertex};
use fnv::FnvHashMap;
use std::fmt::Debug;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};
use wgpu::Backend;
use wgpu::util::DeviceExt;

pub struct Descriptors {
    pub wgpu_instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub limits: wgpu::Limits,
    pub backend: Backend,
    pub queue: wgpu::Queue,
    pub bitmap_samplers: BitmapSamplers,
    pub bind_layouts: BindLayouts,
    pub quad: Quad,
    copy_pipeline: Mutex<FnvHashMap<(u32, wgpu::TextureFormat), wgpu::RenderPipeline>>,
    pub shaders: Shaders,
    pipelines: Mutex<FnvHashMap<(u32, wgpu::TextureFormat), Arc<Pipelines>>>,
    pipelines_rgba8_1x: OnceLock<Arc<Pipelines>>,
    pipelines_rgba8_4x: OnceLock<Arc<Pipelines>>,
    pub filters: Filters,
}

impl Debug for Descriptors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Descriptors")
    }
}

impl Descriptors {
    pub fn new(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Self {
        let limits = device.limits();
        let bind_layouts = BindLayouts::new(&device);
        let bitmap_samplers = BitmapSamplers::new(&device);
        let shaders = Shaders::new(&device);
        let quad = Quad::new(&device);
        let filters = Filters::new(&device);
        let backend = adapter.get_info().backend;

        Self {
            wgpu_instance: instance,
            adapter,
            device,
            limits,
            backend,
            queue,
            bitmap_samplers,
            bind_layouts,
            quad,
            copy_pipeline: Default::default(),
            shaders,
            pipelines: Default::default(),
            pipelines_rgba8_1x: OnceLock::new(),
            pipelines_rgba8_4x: OnceLock::new(),
            filters,
        }
    }

    pub fn copy_pipeline(
        &self,
        format: wgpu::TextureFormat,
        msaa_sample_count: u32,
    ) -> wgpu::RenderPipeline {
        let mut pipelines = self
            .copy_pipeline
            .lock()
            .expect("Pipelines should not be already locked");
        pipelines
            .entry((msaa_sample_count, format))
            .or_insert_with(|| {
                let copy_texture_pipeline_layout =
                    &self
                        .device
                        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                            label: create_debug_label!("Copy pipeline layout").as_deref(),
                            bind_group_layouts: &[None, None, Some(&self.bind_layouts.bitmap)],
                            immediate_size: 0,
                        });
                self.device
                    .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: create_debug_label!("Copy pipeline").as_deref(),
                        layout: Some(copy_texture_pipeline_layout),
                        vertex: wgpu::VertexState {
                            module: &self.shaders.copy_shader,
                            entry_point: Some("main_vertex"),
                            buffers: &[],
                            compilation_options: Default::default(),
                        },
                        fragment: Some(wgpu::FragmentState {
                            module: &self.shaders.copy_shader,
                            entry_point: Some("main_fragment"),
                            targets: &[Some(wgpu::ColorTargetState {
                                format,
                                // All of our blending has been done by now, so we want
                                // to overwrite the target pixels without any blending
                                blend: Some(wgpu::BlendState::REPLACE),
                                write_mask: Default::default(),
                            })],
                            compilation_options: Default::default(),
                        }),
                        primitive: wgpu::PrimitiveState {
                            topology: wgpu::PrimitiveTopology::TriangleList,
                            strip_index_format: None,
                            front_face: wgpu::FrontFace::Ccw,
                            cull_mode: None,
                            polygon_mode: wgpu::PolygonMode::default(),
                            unclipped_depth: false,
                            conservative: false,
                        },
                        depth_stencil: None,
                        multisample: wgpu::MultisampleState {
                            count: msaa_sample_count,
                            mask: !0,
                            alpha_to_coverage_enabled: false,
                        },
                        multiview_mask: None,
                        cache: None,
                    })
            })
            .clone()
    }

    pub fn pipelines(&self, msaa_sample_count: u32, format: wgpu::TextureFormat) -> Arc<Pipelines> {
        if format == wgpu::TextureFormat::Rgba8Unorm {
            if msaa_sample_count == 1 {
                if let Some(p) = self.pipelines_rgba8_1x.get() {
                    return Arc::clone(p);
                }
            } else if msaa_sample_count == 4 {
                if let Some(p) = self.pipelines_rgba8_4x.get() {
                    return Arc::clone(p);
                }
            }
        }
        let mut pipelines = self
            .pipelines
            .lock()
            .expect("Pipelines should not be already locked");
        let arc = pipelines
            .entry((msaa_sample_count, format))
            .or_insert_with(|| {
                Arc::new(Pipelines::new(
                    &self.device,
                    &self.shaders,
                    format,
                    msaa_sample_count,
                    &self.bind_layouts,
                ))
            })
            .clone();
        if format == wgpu::TextureFormat::Rgba8Unorm {
            if msaa_sample_count == 1 {
                let _ = self.pipelines_rgba8_1x.set(Arc::clone(&arc));
            } else if msaa_sample_count == 4 {
                let _ = self.pipelines_rgba8_4x.set(Arc::clone(&arc));
            }
        }
        arc
    }
}

/// Maximum number of quads that can be merged into a single batched `draw_indexed` call
/// using `Quad::index_buffer` (48 KB static GPU index buffer).
pub const MAX_BATCHED_QUADS: u32 = 2048;

pub struct Quad {
    pub vertex_buffer: wgpu::Buffer,
    pub vertices_pos: Range<wgpu::BufferAddress>,
    pub vertices_pos_uv: Range<wgpu::BufferAddress>,
    pub vertices_pos_color: Range<wgpu::BufferAddress>,
    pub vertices_filter: Range<wgpu::BufferAddress>,
    pub vertices_filter_with_blur: Range<wgpu::BufferAddress>,
    pub index_buffer: wgpu::Buffer,
    pub indices_quad: Range<u32>,
    pub indices_line: Range<u32>,
    pub indices_line_rect: Range<u32>,
    pub full_index_range: Range<wgpu::BufferAddress>,
}

impl Quad {
    pub fn new(device: &wgpu::Device) -> Self {
        let mut vertex_buffer = BufferBuilder::new(&device.limits(), 0);
        let vertices_pos = vertex_buffer
            .add(&[
                PosVertex {
                    position: [0.0, 0.0],
                },
                PosVertex {
                    position: [1.0, 0.0],
                },
                PosVertex {
                    position: [1.0, 1.0],
                },
                PosVertex {
                    position: [0.0, 1.0],
                },
            ])
            .expect("Quad vertices must fit");
        let vertices_pos_uv = vertex_buffer
            .add(&[
                PosUvVertex {
                    position: [0.0, 0.0],
                    uv: [0.0, 0.0, 1.0],
                },
                PosUvVertex {
                    position: [1.0, 0.0],
                    uv: [1.0, 0.0, 1.0],
                },
                PosUvVertex {
                    position: [1.0, 1.0],
                    uv: [1.0, 1.0, 1.0],
                },
                PosUvVertex {
                    position: [0.0, 1.0],
                    uv: [0.0, 1.0, 1.0],
                },
            ])
            .expect("Quad vertices must fit");
        let vertices_pos_color = vertex_buffer
            .add(&[
                PosColorVertex {
                    position: [0.0, 0.0],
                    color: [1.0, 1.0, 1.0, 1.0],
                },
                PosColorVertex {
                    position: [1.0, 0.0],
                    color: [1.0, 1.0, 1.0, 1.0],
                },
                PosColorVertex {
                    position: [1.0, 1.0],
                    color: [1.0, 1.0, 1.0, 1.0],
                },
                PosColorVertex {
                    position: [0.0, 1.0],
                    color: [1.0, 1.0, 1.0, 1.0],
                },
            ])
            .expect("Quad vertices must fit");
        let filter_vertices = vertex_buffer
            .add(&[
                FilterVertex {
                    position: [0.0, 0.0],
                    uv: [0.0, 0.0],
                },
                FilterVertex {
                    position: [1.0, 0.0],
                    uv: [1.0, 0.0],
                },
                FilterVertex {
                    position: [1.0, 1.0],
                    uv: [1.0, 1.0],
                },
                FilterVertex {
                    position: [0.0, 1.0],
                    uv: [0.0, 1.0],
                },
            ])
            .expect("Filter vertices must fit");
        let filter_with_blur_vertices = vertex_buffer
            .add(&[
                FilterVertexWithBlur {
                    position: [0.0, 0.0],
                    source_uv: [0.0, 0.0],
                    blur_uv: [0.0, 0.0],
                },
                FilterVertexWithBlur {
                    position: [1.0, 0.0],
                    source_uv: [1.0, 0.0],
                    blur_uv: [1.0, 0.0],
                },
                FilterVertexWithBlur {
                    position: [1.0, 1.0],
                    source_uv: [1.0, 1.0],
                    blur_uv: [1.0, 1.0],
                },
                FilterVertexWithBlur {
                    position: [0.0, 1.0],
                    source_uv: [0.0, 1.0],
                    blur_uv: [0.0, 1.0],
                },
            ])
            .expect("Filter-with-blur vertices must fit");

        let vbo = vertex_buffer.finish(
            device,
            Some("Quad vertices".to_string()),
            wgpu::BufferUsages::VERTEX,
        );

        let mut indices: Vec<u32> = Vec::with_capacity((MAX_BATCHED_QUADS as usize) * 6 + 5);
        for q in 0..MAX_BATCHED_QUADS {
            let base = q * 4;
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        let line_rect_start = indices.len() as u32;
        indices.extend_from_slice(&[0, 1, 2, 3, 0]);
        let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Quad indices"),
            contents: bytemuck::cast_slice(&indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        let indices_quad = 0..6;
        let indices_line = 0..2;
        let indices_line_rect = line_rect_start..(line_rect_start + 5);
        let full_index_range = 0..index_buffer.size();

        Self {
            vertex_buffer: vbo,
            vertices_pos,
            vertices_pos_uv,
            vertices_pos_color,
            vertices_filter: filter_vertices,
            vertices_filter_with_blur: filter_with_blur_vertices,
            index_buffer,
            indices_quad,
            indices_line,
            indices_line_rect,
            full_index_range,
        }
    }
}
