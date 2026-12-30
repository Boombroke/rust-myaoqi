use crate::backend::RenderTargetMode;
use crate::blend::BlendType;
use crate::blend::TrivialBlend;
use crate::buffer_pool::TexturePool;
use crate::mesh::{DrawType, Mesh, as_mesh};
use crate::surface::Surface;
use crate::surface::buffers::{ChunkBufferBuilder, ChunkBuffers, DrawOffsets, DrawVertices};
use crate::surface::chunk::{Chunk, ChunkBlendMode, DrawCommand};
use crate::surface::mask::{MaskMode, MaskState};
use crate::surface::target::{CommandTarget, PoolOrArcTexture};
use crate::{Descriptors, Pipelines, PosUvVertex, as_texture};
use ruffle_render::backend::ShapeHandle;
use ruffle_render::bitmap::{BitmapHandle, PixelRegion, PixelSnapping};
use ruffle_render::commands::{CommandHandler, CommandList, RenderBlendMode};
use ruffle_render::lines::{emulate_line, emulate_line_rect};
use ruffle_render::matrix::Matrix;
use ruffle_render::quality::StageQuality;
use ruffle_render::transform::Transform;
use std::mem;
use swf::{BlendMode, Color, ColorTransform, Twips};
use wgpu::Backend;
use wgpu_profiler::Scope;

#[derive(Copy, Clone)]
pub enum LayerRef<'a> {
    None,
    Current,
    Parent(&'a CommandTarget),
}

/// Stream-executes a `CommandList` onto `target`, flushing draw chunks immediately whenever
/// pooled offscreen blend textures would otherwise accumulate — keeping peak offscreen blend
/// VRAM bounded to ~1 texture (8 MB) instead of dozens of simultaneous full-stage targets.
#[expect(clippy::too_many_arguments)]
pub fn execute_commands_streaming<'a, 'global: 'a>(
    commands: CommandList,
    pipelines: &'a Pipelines,
    target: &'a CommandTarget,
    exec_mask_state: &'a mut MaskState,
    descriptors: &'a Descriptors,
    staging_belt: &'a mut wgpu::util::StagingBelt,
    chunk_buffers: &'a mut ChunkBuffers,
    draw_encoder: &'a mut Scope<'global, wgpu::CommandEncoder>,
    meshes: &'a Vec<Mesh>,
    quality: StageQuality,
    nearest_layer: LayerRef<'a>,
    texture_pool: &'a mut TexturePool,
) {
    let mut handler = WgpuCommandHandler::new(
        pipelines,
        target,
        exec_mask_state,
        descriptors,
        staging_belt,
        chunk_buffers,
        draw_encoder,
        meshes,
        quality,
        nearest_layer,
        texture_pool,
    );
    commands.execute(&mut handler);
    handler.flush_current();
    handler.chunk_buffer_builder.recycle_into(handler.chunk_buffers);
}

struct WgpuCommandHandler<'a, 'global: 'a> {
    pipelines: &'a Pipelines,
    target: &'a CommandTarget,
    exec_mask_state: &'a mut MaskState,
    descriptors: &'a Descriptors,
    quality: StageQuality,
    width: u32,
    height: u32,
    nearest_layer: LayerRef<'a>,
    meshes: &'a Vec<Mesh>,
    staging_belt: &'a mut wgpu::util::StagingBelt,
    chunk_buffers: &'a mut ChunkBuffers,
    draw_encoder: &'a mut Scope<'global, wgpu::CommandEncoder>,
    texture_pool: &'a mut TexturePool,
    emulate_lines: bool,

    current: Vec<DrawCommand>,
    chunk_buffer_builder: ChunkBufferBuilder,
    needs_stencil: bool,
    mask_state: MaskState,
    active_blend: TrivialBlend,
    inflight_pool_textures: usize,
}

impl<'a, 'global: 'a> WgpuCommandHandler<'a, 'global> {
    #[expect(clippy::too_many_arguments)]
    fn new(
        pipelines: &'a Pipelines,
        target: &'a CommandTarget,
        exec_mask_state: &'a mut MaskState,
        descriptors: &'a Descriptors,
        staging_belt: &'a mut wgpu::util::StagingBelt,
        chunk_buffers: &'a mut ChunkBuffers,
        draw_encoder: &'a mut Scope<'global, wgpu::CommandEncoder>,
        meshes: &'a Vec<Mesh>,
        quality: StageQuality,
        nearest_layer: LayerRef<'a>,
        texture_pool: &'a mut TexturePool,
    ) -> Self {
        let chunk_buffer_builder = ChunkBufferBuilder::new(chunk_buffers, &descriptors.limits);

        // DirectX does support drawing lines, but it's very inconsistent.
        // With MSAA, lines have 1.4px thickness, which makes them too thick.
        // Without MSAA, lines have 1px thickness, but their placement is sometimes off.
        let emulate_lines = descriptors.backend == Backend::Dx12;

        Self {
            pipelines,
            target,
            exec_mask_state,
            descriptors,
            quality,
            width: target.width(),
            height: target.height(),
            nearest_layer,
            meshes,
            staging_belt,
            chunk_buffers,
            draw_encoder,
            texture_pool,
            emulate_lines,

            current: vec![],
            chunk_buffer_builder,
            needs_stencil: false,
            mask_state: MaskState::empty(),
            active_blend: TrivialBlend::Normal,
            inflight_pool_textures: 0,
        }
    }

    fn flush_current(&mut self) {
        if self.current.is_empty() {
            return;
        }
        let chunk = mem::take(&mut self.current);
        let needs_stencil = self.needs_stencil;
        let chunk_buffer_builder = mem::replace(
            &mut self.chunk_buffer_builder,
            ChunkBufferBuilder::empty(&self.descriptors.limits),
        );
        self.needs_stencil = self.mask_state.count > 0;
        self.inflight_pool_textures = 0;

        Surface::execute_chunk(
            self.pipelines,
            self.target,
            self.exec_mask_state,
            self.descriptors,
            self.staging_belt,
            self.chunk_buffers,
            self.draw_encoder,
            self.nearest_layer,
            self.texture_pool,
            Chunk::Draw {
                chunk,
                needs_stencil,
                chunk_buffer_builder,
            },
        );
        self.chunk_buffer_builder =
            ChunkBufferBuilder::new(self.chunk_buffers, &self.descriptors.limits);
    }

    fn child_layer(&self) -> LayerRef<'a> {
        match self.nearest_layer {
            LayerRef::Current => LayerRef::Parent(self.target),
            layer => layer,
        }
    }

    fn push_command(&mut self, command: DrawCommand) {
        if let Some(existing) = self.current.last_mut()
            && existing.try_merge(&command)
        {
            return;
        }
        self.current.push(command);
    }

    fn add_to_current(
        &mut self,
        transform: &Transform,
        instance: &mut Option<u32>,
        vertices: DrawVertices,
        command_builder: impl FnOnce(DrawOffsets) -> DrawCommand,
    ) {
        let result = match *instance {
            Some(existing) => Ok(existing),
            None => self.chunk_buffer_builder.add_transform(transform),
        };
        let result = match result {
            Ok(new_instance) => {
                *instance = Some(new_instance);
                self.chunk_buffer_builder
                    .add_draw(&self.descriptors.quad, new_instance, vertices)
            }
            Err(e) => Err((e, vertices)),
        };

        match result {
            Ok(offsets) => {
                self.push_command(command_builder(offsets));
            }
            Err((_, vertices)) => {
                self.flush_current();
                // The transform may already have been written to the old builder, but it's not valid
                // in the new one - so we must write it again.
                let new_instance = self
                    .chunk_buffer_builder
                    .add_transform(transform)
                    .expect("Buffer must be able to fit a new transform, it was just emptied");
                *instance = Some(new_instance);
                let offsets = self
                    .chunk_buffer_builder
                    .add_draw(&self.descriptors.quad, new_instance, vertices)
                    .expect("Buffer must be able to fit a new thing, it was just emptied");
                self.push_command(command_builder(offsets));
            }
        }
    }
}

impl CommandHandler for WgpuCommandHandler<'_, '_> {
    fn blend(&mut self, commands: CommandList, blend_mode: RenderBlendMode) {
        self.blend_with_bounds(commands, blend_mode, None);
    }

    fn blend_with_bounds(
        &mut self,
        commands: CommandList,
        blend_mode: RenderBlendMode,
        bounds: Option<PixelRegion>,
    ) {
        let blend_type = BlendType::from(blend_mode.clone());

        // Inside an already-active hardware inline blend (Add/Screen), nested Normal, Layer,
        // same-mode, or compatible additive/screen child blends execute directly in the same
        // render pass with zero offscreen render target allocation.
        if self.active_blend != TrivialBlend::Normal {
            if matches!(
                blend_mode,
                RenderBlendMode::Builtin(BlendMode::Normal | BlendMode::Layer)
            ) || matches!(blend_type, BlendType::Trivial(t) if t == self.active_blend)
                || (self.active_blend == TrivialBlend::Screen
                    && matches!(
                        blend_mode,
                        RenderBlendMode::Builtin(BlendMode::HardLight | BlendMode::Overlay)
                    ))
            {
                crate::INLINE_BLENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                commands.execute(self);
                return;
            }
            if matches!(self.active_blend, TrivialBlend::Add | TrivialBlend::Screen) {
                let child_inline = match &blend_mode {
                    RenderBlendMode::Builtin(BlendMode::Add)
                        if is_inline_blend_tree(&commands, BlendMode::Add) =>
                    {
                        Some(TrivialBlend::Add)
                    }
                    RenderBlendMode::Builtin(
                        BlendMode::Screen | BlendMode::HardLight | BlendMode::Overlay,
                    ) if is_inline_blend_tree(&commands, BlendMode::Screen) => {
                        Some(TrivialBlend::Screen)
                    }
                    _ => None,
                };
                if let Some(child_blend) = child_inline {
                    crate::INLINE_BLENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let prev = self.active_blend;
                    self.active_blend = child_blend;
                    commands.execute(self);
                    self.active_blend = prev;
                    return;
                }
            }
        }

        // Hardware inline fast path: Normal, pure-grouping Layer, associative Add/Screen
        // (including stenciled shapes/bitmaps & nested Normal/Layer/same blends), single-leaf
        // Subtract, and simple-leaf HardLight/Overlay glow particles (mapped to native GPU Screen
        // blend — eliminates 66+ full-stage VkCopyImage/RenderPass cycles per frame in Aoqi Plaza!).
        if self.active_blend == TrivialBlend::Normal {
            if let BlendType::Trivial(trivial) = blend_type
                && can_inline_trivial_blend(&commands, &blend_mode, trivial)
            {
                crate::INLINE_BLENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.active_blend = trivial;
                commands.execute(self);
                self.active_blend = TrivialBlend::Normal;
                return;
            }
            if matches!(
                blend_mode,
                RenderBlendMode::Builtin(BlendMode::HardLight | BlendMode::Overlay)
            ) && is_inline_blend_tree(&commands, BlendMode::Screen)
            {
                crate::INLINE_BLENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.active_blend = TrivialBlend::Screen;
                commands.execute(self);
                self.active_blend = TrivialBlend::Normal;
                return;
            }
            // Hardware-exact single-leaf Multiply on the opaque main stage (`Da == 1.0`):
            // eliminates 22+ full-stage offscreen Multiply targets per frame in Pet Bag / Login!
            if matches!(blend_mode, RenderBlendMode::Builtin(BlendMode::Multiply))
                && matches!(self.nearest_layer, LayerRef::None)
                && is_single_leaf_blend_tree(&commands)
            {
                crate::INLINE_BLENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.active_blend = TrivialBlend::Multiply;
                commands.execute(self);
                self.active_blend = TrivialBlend::Normal;
                return;
            }
        }
        crate::record_offscreen_blend(&blend_mode);

        // Clamp tight bounding rect to current surface viewport.
        let clamped_bounds = if let Some(r) = bounds {
            let x0 = r.x_min.min(self.width);
            let y0 = r.y_min.min(self.height);
            let x1 = r.x_max.min(self.width);
            let y1 = r.y_max.min(self.height);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            Some(PixelRegion::encompassing_pixels_i32(
                (x0 as i32, y0 as i32),
                (x1 as i32, y1 as i32),
            ))
        } else {
            None
        };

        // Release any pooled offscreen textures already retained in `self.current` BEFORE
        // allocating this offscreen surface so `texture_pool` reuses the exact same VkImage!
        if self.inflight_pool_textures > 0
            || matches!(blend_type, BlendType::Complex(_) | BlendType::Shader(_))
        {
            self.flush_current();
        }

        // Offscreen blend layers (Add/Multiply/Screen/Layer/Overlay/HardLight) do not need 4x MSAA
        // resolve buffers at 1080p+; 1x sample cuts blend VRAM by 5x and fillrate by 4x.
        let surface = if self.width.saturating_mul(self.height) > 960 * 560
            || self.quality == StageQuality::Low
        {
            Surface::with_pipelines(
                StageQuality::Low,
                1,
                self.width,
                self.height,
                wgpu::TextureFormat::Rgba8Unorm,
                self.descriptors
                    .pipelines(1, wgpu::TextureFormat::Rgba8Unorm),
            )
        } else {
            Surface::new(
                self.descriptors,
                self.quality,
                self.width,
                self.height,
                wgpu::TextureFormat::Rgba8Unorm,
            )
        };
        let target_layer = if let RenderBlendMode::Builtin(BlendMode::Layer) = &blend_mode {
            LayerRef::Current
        } else {
            self.child_layer()
        };

        // Scissored sub-rect blending for HardLight/Overlay/Multiply/Trivial offscreen sprites:
        // avoids clearing, copying, and shading 2,000,000 pixels for a 100x100 sprite!
        let allow_scissor = !matches!(blend_type, BlendType::Shader(_))
            && !matches!(
                blend_mode,
                RenderBlendMode::Builtin(BlendMode::Layer | BlendMode::Alpha | BlendMode::Erase)
            );
        let effective_bounds = if allow_scissor { clamped_bounds } else { None };
        let clear_color = blend_type.default_color();
        let target_mode = if let Some(r) = effective_bounds
            && clear_color == wgpu::Color::TRANSPARENT
            && !commands_need_stencil(&commands)
            && u64::from(r.width()) * u64::from(r.height()) * 2
                < u64::from(self.width) * u64::from(self.height)
        {
            RenderTargetMode::FreshWithScissorClear(r)
        } else {
            RenderTargetMode::FreshWithColor(clear_color)
        };

        let target = surface.draw_commands(
            target_mode,
            self.descriptors,
            self.meshes,
            commands,
            self.staging_belt,
            self.chunk_buffers,
            self.draw_encoder,
            target_layer,
            self.texture_pool,
        );
        target.ensure_cleared(self.draw_encoder);

        // We currently do not support shader blends in masks. In order not to
        // break other parts of the scene, we just fall back to a normal blend.
        //
        // TODO Add support for shader blends in masks.
        let is_shader_blend_in_mask =
            self.mask_state.count > 0 && matches!(blend_type, BlendType::Shader(_));
        let blend_type = if is_shader_blend_in_mask {
            BlendType::Trivial(TrivialBlend::Normal)
        } else {
            blend_type
        };

        match blend_type {
            BlendType::Trivial(blend_mode) => {
                let tw = target.width().max(1);
                let th = target.height().max(1);
                let texture = target.take_color_texture();
                let is_pooled = matches!(texture, PoolOrArcTexture::Pool(_));
                let bind_group = texture.bitmap_bind_group().cloned().unwrap_or_else(|| {
                    self.descriptors
                        .device
                        .create_bind_group(&wgpu::BindGroupDescriptor {
                            layout: &self.descriptors.bind_layouts.bitmap,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::TextureView(texture.view()),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: wgpu::BindingResource::Sampler(
                                        self.descriptors.bitmap_samplers.get_sampler(false, false),
                                    ),
                                },
                            ],
                            label: None,
                        })
                });
                if let Some(r) = effective_bounds {
                    let u0 = r.x_min as f32 / tw as f32;
                    let u1 = r.x_max as f32 / tw as f32;
                    let v0 = r.y_min as f32 / th as f32;
                    let v1 = r.y_max as f32 / th as f32;
                    let vertices = &[
                        PosUvVertex::new(0.0, 0.0, u0, v0, 1.0),
                        PosUvVertex::new(1.0, 0.0, u1, v0, 1.0),
                        PosUvVertex::new(1.0, 1.0, u1, v1, 1.0),
                        PosUvVertex::new(0.0, 1.0, u0, v1, 1.0),
                    ];
                    let transform = Transform {
                        matrix: Matrix {
                            a: r.width() as f32,
                            b: 0.0,
                            c: 0.0,
                            d: r.height() as f32,
                            tx: Twips::from_pixels_i32(r.x_min as i32),
                            ty: Twips::from_pixels_i32(r.y_min as i32),
                        },
                        tz: 0.0,
                        color_transform: Default::default(),
                        perspective_projection: None,
                    };
                    self.add_to_current(
                        &transform,
                        &mut None,
                        DrawVertices::CustomPosUvQuad(bytemuck::cast_slice(vertices)),
                        |draw_offsets| DrawCommand::RenderTexture {
                            _texture: Some(texture),
                            binds: bind_group,
                            draw_offsets,
                            blend_mode,
                            render_stage3d: false,
                            batched_color: None,
                        },
                    );
                } else {
                    let transform = Transform {
                        matrix: Matrix::scale(tw as f32, th as f32),
                        tz: 0.0,
                        color_transform: Default::default(),
                        perspective_projection: None,
                    };
                    self.add_to_current(
                        &transform,
                        &mut None,
                        DrawVertices::PosUvQuad,
                        |draw_offsets| DrawCommand::RenderTexture {
                            _texture: Some(texture),
                            binds: bind_group,
                            draw_offsets,
                            blend_mode,
                            render_stage3d: false,
                            batched_color: None,
                        },
                    );
                }
                if is_pooled {
                    self.inflight_pool_textures += 1;
                }
            }
            blend_type => {
                self.flush_current();
                let chunk_blend_mode = match blend_type {
                    BlendType::Complex(complex) => ChunkBlendMode::Complex(complex),
                    BlendType::Shader(shader) => ChunkBlendMode::Shader(shader),
                    _ => unreachable!(),
                };
                let needs_stencil = self.mask_state.count > 0;
                // Execute complex/shader blend immediately and drop `texture` back to
                // `texture_pool` right away!
                Surface::execute_chunk(
                    self.pipelines,
                    self.target,
                    self.exec_mask_state,
                    self.descriptors,
                    self.staging_belt,
                    self.chunk_buffers,
                    self.draw_encoder,
                    self.nearest_layer,
                    self.texture_pool,
                    Chunk::Blend {
                        texture: target.take_color_texture(),
                        blend_mode: chunk_blend_mode,
                        needs_stencil,
                        bounds: effective_bounds,
                    },
                );
                self.needs_stencil = self.mask_state.count > 0;
            }
        }
    }

    fn render_bitmap(
        &mut self,
        bitmap: BitmapHandle,
        mut transform: Transform,
        smoothing: bool,
        pixel_snapping: PixelSnapping,
        region: PixelRegion,
    ) {
        let texture = as_texture(&bitmap);

        pixel_snapping.apply(&mut transform.matrix);
        transform.matrix *= Matrix::scale(region.width() as f32, region.height() as f32);

        let binds = texture.bind_group(
            false,
            smoothing,
            &self.descriptors.device,
            &self.descriptors.bind_layouts.bitmap,
            bitmap.clone(),
            &self.descriptors.bitmap_samplers,
        );

        let blend_mode = self.active_blend;
        let texture_width = texture.orig_width.max(1);
        let texture_height = texture.orig_height.max(1);

        if region.x_min == 0
            && region.y_min == 0
            && region.width() == texture_width
            && region.height() == texture_height
        {
            // Special case "full texture" so that we can merge subsequent draw calls via instancing
            self.add_to_current(&transform, &mut None, DrawVertices::PosUvQuad, |draw_offsets| {
                DrawCommand::RenderTexture {
                    _texture: Some(PoolOrArcTexture::Manual((
                        texture.texture.clone(),
                        texture.view.clone(),
                    ))),
                    binds: binds.bind_group.clone(),
                    draw_offsets,
                    blend_mode,
                    render_stage3d: false,
                    batched_color: None,
                }
            });
        } else {
            let (u0, u1, v0, v1) = (
                region.x_min as f32 / texture_width as f32,
                region.x_max as f32 / texture_width as f32,
                region.y_min as f32 / texture_height as f32,
                region.y_max as f32 / texture_height as f32,
            );
            if transform.tz == 0.0 && transform.perspective_projection.is_none() {
                // Multi-quad CPU-pretransformed batching: collapses hundreds of consecutive
                // `FontAtlas` text glyphs & spritesheet sub-rects sharing the same texture,
                // blend mode, and color transform into ONE single `draw_indexed` call!
                let m = &transform.matrix;
                let tx = m.tx.to_pixels() as f32;
                let ty = m.ty.to_pixels() as f32;
                let vertices = [
                    PosUvVertex::new(tx, ty, u0, v0, 1.0),
                    PosUvVertex::new(m.a + tx, m.b + ty, u1, v0, 1.0),
                    PosUvVertex::new(m.a + m.c + tx, m.b + m.d + ty, u1, v1, 1.0),
                    PosUvVertex::new(m.c + tx, m.d + ty, u0, v1, 1.0),
                ];
                let vertex_bytes: &[u8] = bytemuck::cast_slice(&vertices);
                let color_key = (
                    transform.color_transform.mult_rgba_normalized(),
                    transform.color_transform.add_rgba_normalized(),
                );
                let max_indices = crate::descriptors::MAX_BATCHED_QUADS * 6;
                if let Some(DrawCommand::RenderTexture {
                    binds: prev_binds,
                    blend_mode: prev_blend,
                    render_stage3d: false,
                    batched_color: Some(prev_color),
                    draw_offsets,
                    ..
                }) = self.current.last_mut()
                    && *prev_binds == binds.bind_group
                    && *prev_blend == blend_mode
                    && *prev_color == color_key
                    && draw_offsets.vertex_buffer.is_none()
                    && draw_offsets.indices.end + 6 <= max_indices
                    && draw_offsets.vertices.end == self.chunk_buffer_builder.vertices_len()
                    && let Ok(range) = self.chunk_buffer_builder.append_vertices(vertex_bytes)
                {
                    draw_offsets.vertices.end = range.end;
                    draw_offsets.indices.end += 6;
                    return;
                }
                let batch_transform = Transform {
                    matrix: Matrix::IDENTITY,
                    tz: 0.0,
                    color_transform: transform.color_transform,
                    perspective_projection: None,
                };
                self.add_to_current(
                    &batch_transform,
                    &mut None,
                    DrawVertices::CustomPosUvQuad(vertex_bytes),
                    |draw_offsets| DrawCommand::RenderTexture {
                        _texture: Some(PoolOrArcTexture::Manual((
                            texture.texture.clone(),
                            texture.view.clone(),
                        ))),
                        binds: binds.bind_group.clone(),
                        draw_offsets,
                        blend_mode,
                        render_stage3d: false,
                        batched_color: Some(color_key),
                    },
                );
            } else {
                let vertices = &[
                    PosUvVertex::new(0.0, 0.0, u0, v0, 1.0),
                    PosUvVertex::new(1.0, 0.0, u1, v0, 1.0),
                    PosUvVertex::new(1.0, 1.0, u1, v1, 1.0),
                    PosUvVertex::new(0.0, 1.0, u0, v1, 1.0),
                ];
                self.add_to_current(
                    &transform,
                    &mut None,
                    DrawVertices::CustomPosUvQuad(bytemuck::cast_slice(vertices)),
                    |draw_offsets| DrawCommand::RenderTexture {
                        _texture: Some(PoolOrArcTexture::Manual((
                            texture.texture.clone(),
                            texture.view.clone(),
                        ))),
                        binds: binds.bind_group.clone(),
                        draw_offsets,
                        blend_mode,
                        render_stage3d: false,
                        batched_color: None,
                    },
                );
            }
        };
    }

    fn render_stage3d(&mut self, bitmap: BitmapHandle, mut transform: Transform) {
        {
            let texture = as_texture(&bitmap);
            transform.matrix *= Matrix::scale(
                texture.texture.width() as f32,
                texture.texture.height() as f32,
            );
        }
        let texture = as_texture(&bitmap);

        let binds = texture.bind_group(
            false,
            false,
            &self.descriptors.device,
            &self.descriptors.bind_layouts.bitmap,
            bitmap.clone(),
            &self.descriptors.bitmap_samplers,
        );
        self.add_to_current(
            &transform,
            &mut None,
            DrawVertices::PosUvQuad,
            |draw_offsets| DrawCommand::RenderTexture {
                _texture: Some(PoolOrArcTexture::Manual((
                    texture.texture.clone(),
                    texture.view.clone(),
                ))),
                draw_offsets,
                blend_mode: TrivialBlend::Normal,
                render_stage3d: true,
                batched_color: None,
                binds: binds.bind_group.clone(),
            },
        );
    }

    fn render_shape(&mut self, shape: ShapeHandle, transform: Transform) {
        let mesh = as_mesh(&shape);
        let mut instance = None;
        for draw in &mesh.draws {
            let indices = if self.mask_state.mode != MaskMode::DrawMaskStencil
                && self.mask_state.mode != MaskMode::ClearMaskStencil
            {
                draw.indices.clone()
            } else {
                // Omit strokes when drawing a mask stencil.
                draw.mask_indices.clone()
            };
            if indices.is_empty() {
                continue;
            }

            let vertices = DrawVertices::CustomBuffers {
                vertex_buffer: draw.vertex_buffer.clone(),
                vertex_range: draw.vertices.clone(),
                base_vertex: draw.base_vertex,
                index_buffer: mesh.index_buffer.clone(),
                indices,
            };
            let active_blend = self.active_blend;
            match &draw.draw_type {
                DrawType::Color => {
                    self.add_to_current(&transform, &mut instance, vertices, |draw_offsets| {
                        DrawCommand::DrawColor {
                            draw_offsets,
                            blend_mode: active_blend,
                        }
                    });
                }
                DrawType::Gradient { bind_group } => {
                    self.add_to_current(&transform, &mut instance, vertices, |draw_offsets| {
                        DrawCommand::RenderGradient {
                            bind_group: bind_group.clone(),
                            draw_offsets,
                            blend_mode: active_blend,
                        }
                    });
                }
                DrawType::Bitmap { binds } => {
                    self.add_to_current(&transform, &mut instance, vertices, |draw_offsets| {
                        DrawCommand::RenderTexture {
                            _texture: None,
                            binds: binds.bind_group.clone(),
                            blend_mode: active_blend,
                            render_stage3d: false,
                            batched_color: None,
                            draw_offsets,
                        }
                    });
                }
            }
        }
    }

    fn draw_rect(&mut self, color: Color, matrix: Matrix) {
        let active_blend = self.active_blend;
        self.add_to_current(
            &Transform {
                matrix,
                tz: 0.0,
                color_transform: ColorTransform::multiply_from(color),
                perspective_projection: None,
            },
            &mut None,
            DrawVertices::PosColorQuad,
            |draw_offsets| DrawCommand::DrawColor {
                draw_offsets,
                blend_mode: active_blend,
            },
        );
    }

    fn draw_line(&mut self, color: Color, mut matrix: Matrix) {
        if self.emulate_lines {
            let mut cl = CommandList::new();
            emulate_line(&mut cl, color, matrix);
            cl.execute(self);
        } else {
            matrix.tx += Twips::HALF_PX;
            matrix.ty += Twips::HALF_PX;
            self.add_to_current(
                &Transform {
                    matrix,
                    tz: 0.0,
                    color_transform: ColorTransform::multiply_from(color),
                    perspective_projection: None,
                },
                &mut None,
                DrawVertices::Line,
                |draw_offsets| DrawCommand::DrawLine { draw_offsets },
            );
        }
    }

    fn draw_line_rect(&mut self, color: Color, mut matrix: Matrix) {
        if self.emulate_lines {
            let mut cl = CommandList::new();
            emulate_line_rect(&mut cl, color, matrix);
            cl.execute(self);
        } else {
            matrix.tx += Twips::HALF_PX;
            matrix.ty += Twips::HALF_PX;
            self.add_to_current(
                &Transform {
                    matrix,
                    tz: 0.0,
                    color_transform: ColorTransform::multiply_from(color),
                    perspective_projection: None,
                },
                &mut None,
                DrawVertices::RectLine,
                |draw_offsets| DrawCommand::DrawLine { draw_offsets },
            );
        }
    }

    fn push_mask(&mut self) {
        self.needs_stencil = true;
        self.mask_state.push_mask();
        self.push_command(DrawCommand::SetMask(self.mask_state));
    }

    fn activate_mask(&mut self) {
        self.needs_stencil = true;
        self.mask_state.activate_mask();
        self.push_command(DrawCommand::SetMask(self.mask_state));
    }

    fn deactivate_mask(&mut self) {
        self.needs_stencil = true;
        self.mask_state.deactivate_mask();
        self.push_command(DrawCommand::SetMask(self.mask_state));
    }

    fn pop_mask(&mut self) {
        self.needs_stencil = true;
        self.mask_state.pop_mask();
        self.push_command(DrawCommand::SetMask(self.mask_state));
    }

    fn render_alpha_mask(&mut self, maskee_commands: CommandList, mask_commands: CommandList) {
        crate::ALPHA_MASKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.inflight_pool_textures > 0 {
            self.flush_current();
        }
        let surface = if self.width.saturating_mul(self.height) > 960 * 560
            || self.quality == StageQuality::Low
        {
            Surface::with_pipelines(
                StageQuality::Low,
                1,
                self.width,
                self.height,
                wgpu::TextureFormat::Rgba8Unorm,
                self.descriptors
                    .pipelines(1, wgpu::TextureFormat::Rgba8Unorm),
            )
        } else {
            Surface::new(
                self.descriptors,
                self.quality,
                self.width,
                self.height,
                wgpu::TextureFormat::Rgba8Unorm,
            )
        };

        let maskee = surface.draw_commands(
            RenderTargetMode::FreshWithColor(wgpu::Color::TRANSPARENT),
            self.descriptors,
            self.meshes,
            maskee_commands,
            self.staging_belt,
            self.chunk_buffers,
            self.draw_encoder,
            LayerRef::None,
            self.texture_pool,
        );
        maskee.ensure_cleared(self.draw_encoder);
        let matrix = Matrix::scale(maskee.width() as f32, maskee.height() as f32);
        let maskee = maskee.take_color_texture();

        let mask = surface.draw_commands(
            RenderTargetMode::FreshWithColor(wgpu::Color::TRANSPARENT),
            self.descriptors,
            self.meshes,
            mask_commands,
            self.staging_belt,
            self.chunk_buffers,
            self.draw_encoder,
            LayerRef::None,
            self.texture_pool,
        );
        mask.ensure_cleared(self.draw_encoder);
        let mask = mask.take_color_texture();

        let binds = self
            .descriptors
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                layout: &self.descriptors.bind_layouts.alpha_mask,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(maskee.view()),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(mask.view()),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(
                            self.descriptors.bitmap_samplers.get_sampler(false, false),
                        ),
                    },
                ],
                label: None,
            });

        self.add_to_current(
            &Transform {
                matrix,
                tz: 0.0,
                color_transform: Default::default(),
                perspective_projection: None,
            },
            &mut None,
            DrawVertices::PosQuad,
            |draw_offsets| DrawCommand::RenderAlphaMask {
                maskee,
                mask,
                binds,
                draw_offsets,
            },
        );
        self.inflight_pool_textures += 2;
    }
}

fn can_inline_trivial_blend(
    commands: &CommandList,
    mode: &RenderBlendMode,
    trivial: TrivialBlend,
) -> bool {
    use ruffle_render::commands::Command;
    if commands.commands.is_empty() {
        return true;
    }
    match (mode, trivial) {
        // Normal blend never isolates child blends in Flash; always safe to inline.
        (RenderBlendMode::Builtin(BlendMode::Normal), _) => true,
        // Pure-grouping BlendMode::Layer (no descendant Alpha/Erase/Add/Screen/Multiply/etc.)
        // is bit-for-bit identical to direct premultiplied SOURCE_OVER rendering.
        (RenderBlendMode::Builtin(BlendMode::Layer), _) => is_pure_normal_layer_tree(commands),
        // Hardware Add & Screen support leaves, stencil masks (ColorWrites::empty during stencil
        // passes), and nested Normal/same-mode blends directly on the main pass!
        (_, TrivialBlend::Add) => is_inline_blend_tree(commands, BlendMode::Add),
        (_, TrivialBlend::Screen) => is_inline_blend_tree(commands, BlendMode::Screen),
        // Subtract: only inline single leaf (with optional stencil mask) so overlapping shapes
        // still composite normally before subtracting from the background.
        (_, TrivialBlend::Subtract) => {
            let mut leaves = 0usize;
            for c in &commands.commands {
                match c {
                    Command::RenderBitmap { .. }
                    | Command::RenderShape { .. }
                    | Command::DrawRect { .. } => {
                        leaves += 1;
                        if leaves > 1 {
                            return false;
                        }
                    }
                    Command::PushMask
                    | Command::ActivateMask
                    | Command::DeactivateMask
                    | Command::PopMask => {}
                    _ => return false,
                }
            }
            true
        }
        _ => false,
    }
}

fn is_pure_normal_layer_tree(commands: &CommandList) -> bool {
    use ruffle_render::commands::Command;
    commands.commands.iter().all(|c| match c {
        Command::RenderBitmap { .. }
        | Command::RenderShape { .. }
        | Command::DrawRect { .. }
        | Command::DrawLine { .. }
        | Command::DrawLineRect { .. }
        | Command::PushMask
        | Command::ActivateMask
        | Command::DeactivateMask
        | Command::PopMask
        | Command::RenderAlphaMask { .. } => true,
        Command::Blend(sub, RenderBlendMode::Builtin(BlendMode::Normal | BlendMode::Layer))
        | Command::BlendWithBounds(
            sub,
            RenderBlendMode::Builtin(BlendMode::Normal | BlendMode::Layer),
            _,
        ) => is_pure_normal_layer_tree(sub),
        _ => false,
    })
}

fn commands_need_stencil(commands: &CommandList) -> bool {
    use ruffle_render::commands::Command;
    commands.commands.iter().any(|c| match c {
        Command::PushMask
        | Command::ActivateMask
        | Command::DeactivateMask
        | Command::PopMask => true,
        Command::Blend(sub, _) | Command::BlendWithBounds(sub, _, _) => {
            commands_need_stencil(sub)
        }
        _ => false,
    })
}

fn is_single_leaf_blend_tree(commands: &CommandList) -> bool {
    fn count_leaves(commands: &CommandList, leaves: &mut usize) -> bool {
        use ruffle_render::commands::Command;
        for c in &commands.commands {
            match c {
                Command::RenderBitmap { .. }
                | Command::RenderShape { .. }
                | Command::DrawRect { .. } => {
                    *leaves += 1;
                    if *leaves > 1 {
                        return false;
                    }
                }
                Command::PushMask
                | Command::ActivateMask
                | Command::DeactivateMask
                | Command::PopMask => {}
                Command::Blend(
                    sub,
                    RenderBlendMode::Builtin(BlendMode::Normal | BlendMode::Layer),
                )
                | Command::BlendWithBounds(
                    sub,
                    RenderBlendMode::Builtin(BlendMode::Normal | BlendMode::Layer),
                    _,
                ) => {
                    if !count_leaves(sub, leaves) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }
    let mut leaves = 0;
    count_leaves(commands, &mut leaves)
}

fn is_inline_blend_tree(commands: &CommandList, target_mode: BlendMode) -> bool {
    use ruffle_render::commands::Command;
    commands.commands.iter().all(|c| match c {
        Command::RenderBitmap { .. }
        | Command::RenderShape { .. }
        | Command::DrawRect { .. }
        | Command::DrawLine { .. }
        | Command::DrawLineRect { .. }
        | Command::PushMask
        | Command::ActivateMask
        | Command::DeactivateMask
        | Command::PopMask => true,
        Command::Blend(sub, RenderBlendMode::Builtin(m))
        | Command::BlendWithBounds(sub, RenderBlendMode::Builtin(m), _)
            if *m == BlendMode::Normal
                || *m == BlendMode::Layer
                || *m == target_mode
                || matches!(
                    (target_mode, *m),
                    (
                        BlendMode::Add | BlendMode::Screen,
                        BlendMode::Add
                            | BlendMode::Screen
                            | BlendMode::HardLight
                            | BlendMode::Overlay
                    )
                ) =>
        {
            let next_mode = match *m {
                BlendMode::Add => BlendMode::Add,
                BlendMode::Screen | BlendMode::HardLight | BlendMode::Overlay => BlendMode::Screen,
                _ => target_mode,
            };
            is_inline_blend_tree(sub, next_mode)
        }
        _ => false,
    })
}
