use crate::buffer_builder::{BufferBuilder, BufferFull};
use crate::descriptors::{Descriptors, Quad};
use crate::Transforms;
use ruffle_render::transform::Transform;
use std::ops::Range;
use wgpu::util::StagingBelt;

const MAX_UNIFORM_TRANSFORMS_PER_CHUNK: u64 = 1024;
const MAX_STORAGE_TRANSFORMS_PER_CHUNK: u64 = 8192;

pub struct ChunkBuffers {
    pub transforms: wgpu::Buffer,
    pub vertex_buffer: wgpu::Buffer,
    pub bind_group: wgpu::BindGroup,
    pub(crate) scratch_transforms: Vec<u8>,
    pub(crate) scratch_vertices: Vec<u8>,
}

/// Returns true on Vulkan/DX12/Metal desktop GPUs where `transforms` can bind as a
/// read-only storage buffer (allowing 8,192 transforms = 768 KB per single chunk instead
/// of splitting dense Flash scenes into multiple RenderPasses every 682 uniform transforms).
#[inline]
pub fn use_storage_transforms(limits: &wgpu::Limits) -> bool {
    limits.max_storage_buffers_per_shader_stage >= 1
        && limits.max_storage_buffer_binding_size >= 4096 * size_of::<Transforms>() as u64
}

pub fn transforms_per_draw(limits: &wgpu::Limits) -> u64 {
    if use_storage_transforms(limits) {
        let maximum = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size)
            / size_of::<Transforms>() as u64;
        maximum.min(MAX_STORAGE_TRANSFORMS_PER_CHUNK)
    } else {
        let maximum = limits
            .max_uniform_buffer_binding_size
            .min(limits.max_buffer_size)
            / size_of::<Transforms>() as u64;
        maximum.min(MAX_UNIFORM_TRANSFORMS_PER_CHUNK)
    }
}

impl ChunkBuffers {
    pub fn new(descriptors: &Descriptors) -> Self {
        let transform_usage = if use_storage_transforms(&descriptors.limits) {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST
        } else {
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST
        };
        let transforms = descriptors.device.create_buffer(&wgpu::BufferDescriptor {
            label: create_debug_label!("Chunk transform buffer").as_deref(),
            size: transforms_per_draw(&descriptors.limits) * size_of::<Transforms>() as u64,
            usage: transform_usage,
            mapped_at_creation: false,
        });
        let vertex_buffer = descriptors.device.create_buffer(&wgpu::BufferDescriptor {
            label: create_debug_label!("Chunk vertex buffer").as_deref(),
            size: 1024,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = descriptors
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: create_debug_label!("Chunk transforms bind group").as_deref(),
                layout: &descriptors.bind_layouts.transforms,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: transforms.as_entire_binding(),
                }],
            });
        Self {
            transforms,
            bind_group,
            vertex_buffer,
            scratch_transforms: Vec::with_capacity(64 * 1024),
            scratch_vertices: Vec::with_capacity(16 * 1024),
        }
    }

    pub fn ensure_vertex_buffer_fit(&mut self, device: &wgpu::Device, required_size: u64) {
        if self.vertex_buffer.size() < required_size {
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: create_debug_label!("Chunk vertex buffer").as_deref(),
                size: required_size,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
    }
}

#[derive(Clone, Debug)]
pub enum DrawVertices<'a> {
    CustomPosUvQuad(&'a [u8]),
    PosUvQuad,
    PosColorQuad,
    PosQuad,
    Line,
    RectLine,
    CustomBuffers {
        vertex_buffer: wgpu::Buffer,
        vertex_range: Range<wgpu::BufferAddress>,
        base_vertex: i32,
        index_buffer: wgpu::Buffer,
        indices: Range<u32>,
    },
}

#[derive(Clone, Debug)]
pub struct DrawOffsets {
    pub vertex_buffer: Option<wgpu::Buffer>,
    pub index_buffer: wgpu::Buffer,
    pub vertices: Range<wgpu::BufferAddress>,
    pub base_vertex: i32,
    pub indices: Range<u32>,
    pub instances: Range<u32>,
}

impl DrawOffsets {
    pub fn try_merge(&mut self, other: &DrawOffsets) -> bool {
        if self.vertex_buffer == other.vertex_buffer
            && self.index_buffer == other.index_buffer
            && self.vertices == other.vertices
            && self.base_vertex == other.base_vertex
            && self.indices == other.indices
            && self.instances.end == other.instances.start
        {
            // It's the same exact draw and contiguous instances, let's just engulf the instances
            self.instances.end = other.instances.end;
            return true;
        }

        // [NA] We could, in theory, get smart and try to join contiguous meshes. Is it worth it? It would potentially harm the instancing.
        false
    }
}

pub struct ChunkBufferBuilder {
    transforms: BufferBuilder,
    vertices: BufferBuilder,
}

impl ChunkBufferBuilder {
    pub fn empty(limits: &wgpu::Limits) -> Self {
        Self {
            transforms: BufferBuilder::new(limits, 0),
            vertices: BufferBuilder::new(limits, 0),
        }
    }

    pub fn new(chunk_buffers: &mut ChunkBuffers, limits: &wgpu::Limits) -> Self {
        let scratch_t = std::mem::take(&mut chunk_buffers.scratch_transforms);
        let scratch_v = std::mem::take(&mut chunk_buffers.scratch_vertices);
        let mut transforms = BufferBuilder::from_vec(scratch_t, limits, 0);
        transforms.set_buffer_limit(chunk_buffers.transforms.size());
        let vertices = BufferBuilder::from_vec(scratch_v, limits, 0);
        Self {
            transforms,
            vertices,
        }
    }

    #[inline]
    pub fn vertices_len(&self) -> u64 {
        self.vertices.len() as u64
    }

    #[inline]
    pub fn append_vertices(
        &mut self,
        vertex_bytes: &[u8],
    ) -> Result<Range<wgpu::BufferAddress>, BufferFull> {
        self.vertices.add(vertex_bytes)
    }

    pub fn add_transform(&mut self, transform: &Transform) -> Result<u32, BufferFull> {
        let instance = Transforms {
            world_matrix: [
                [transform.matrix.a, transform.matrix.b, 0.0, 0.0],
                [transform.matrix.c, transform.matrix.d, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [
                    transform.matrix.tx.to_pixels() as f32,
                    transform.matrix.ty.to_pixels() as f32,
                    transform.tz as f32,
                    1.0,
                ],
            ],
            mult_color: transform.color_transform.mult_rgba_normalized(),
            add_color: transform.color_transform.add_rgba_normalized(),
        };
        let address = self.transforms.add(&[instance])?;
        Ok((address.start as usize / size_of::<Transforms>()) as u32)
    }

    pub fn add_draw<'a>(
        &mut self,
        quad: &Quad,
        instance: u32,
        vertices: DrawVertices<'a>,
    ) -> Result<DrawOffsets, (BufferFull, DrawVertices<'a>)> {
        let instances = instance..instance + 1;
        Ok(match vertices {
            DrawVertices::CustomPosUvQuad(vertex_bytes) => DrawOffsets {
                vertex_buffer: None,
                index_buffer: quad.index_buffer.clone(),
                vertices: self
                    .vertices
                    .add(vertex_bytes)
                    .map_err(|_| (BufferFull, vertices))?,
                base_vertex: 0,
                indices: quad.indices_quad.clone(),
                instances,
            },
            DrawVertices::PosQuad => DrawOffsets {
                vertex_buffer: Some(quad.vertex_buffer.clone()),
                index_buffer: quad.index_buffer.clone(),
                vertices: quad.vertices_pos.clone(),
                base_vertex: 0,
                indices: quad.indices_quad.clone(),
                instances,
            },
            DrawVertices::PosColorQuad => DrawOffsets {
                vertex_buffer: Some(quad.vertex_buffer.clone()),
                index_buffer: quad.index_buffer.clone(),
                vertices: quad.vertices_pos_color.clone(),
                base_vertex: 0,
                indices: quad.indices_quad.clone(),
                instances,
            },
            DrawVertices::PosUvQuad => DrawOffsets {
                vertex_buffer: Some(quad.vertex_buffer.clone()),
                index_buffer: quad.index_buffer.clone(),
                vertices: quad.vertices_pos_uv.clone(),
                base_vertex: 0,
                indices: quad.indices_quad.clone(),
                instances,
            },
            DrawVertices::Line => DrawOffsets {
                vertex_buffer: Some(quad.vertex_buffer.clone()),
                index_buffer: quad.index_buffer.clone(),
                vertices: quad.vertices_pos_color.clone(),
                base_vertex: 0,
                indices: quad.indices_line.clone(),
                instances,
            },
            DrawVertices::RectLine => DrawOffsets {
                vertex_buffer: Some(quad.vertex_buffer.clone()),
                index_buffer: quad.index_buffer.clone(),
                vertices: quad.vertices_pos_color.clone(),
                base_vertex: 0,
                indices: quad.indices_line_rect.clone(),
                instances,
            },
            DrawVertices::CustomBuffers {
                vertex_buffer,
                vertex_range,
                base_vertex,
                index_buffer,
                indices,
            } => DrawOffsets {
                vertex_buffer: Some(vertex_buffer),
                index_buffer,
                vertices: vertex_range,
                base_vertex,
                indices,
                instances,
            },
        })
    }

    pub fn recycle_into(self, chunk_buffers: &mut ChunkBuffers) {
        let t = self.transforms.into_vec();
        if t.capacity() > chunk_buffers.scratch_transforms.capacity() {
            chunk_buffers.scratch_transforms = t;
        }
        let v = self.vertices.into_vec();
        if v.capacity() > chunk_buffers.scratch_vertices.capacity() {
            chunk_buffers.scratch_vertices = v;
        }
    }

    pub fn copy_to(
        self,
        staging_belt: &mut StagingBelt,
        device: &wgpu::Device,
        draw_encoder: &mut wgpu::CommandEncoder,
        chunk_buffers: &mut ChunkBuffers,
    ) {
        let t = self
            .transforms
            .copy_to_and_recycle(staging_belt, draw_encoder, &chunk_buffers.transforms);
        let v = if self.vertices.len() > 0 {
            chunk_buffers.ensure_vertex_buffer_fit(device, self.vertices.len() as u64);
            self.vertices
                .copy_to_and_recycle(staging_belt, draw_encoder, &chunk_buffers.vertex_buffer)
        } else {
            self.vertices.into_vec()
        };
        chunk_buffers.scratch_transforms = t;
        chunk_buffers.scratch_vertices = v;
    }
}
