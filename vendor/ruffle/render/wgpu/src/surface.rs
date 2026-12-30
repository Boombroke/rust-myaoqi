pub mod buffers;
mod chunk;
mod commands;
pub mod mask;
pub mod target;

use crate::backend::RenderTargetMode;
use crate::blend::ComplexBlend;
use crate::buffer_pool::TexturePool;
use crate::filters::FilterSource;
use crate::mesh::Mesh;
use crate::pixel_bender::{ShaderMode, run_pixelbender_shader_impl};
use crate::surface::buffers::ChunkBuffers;
pub use crate::surface::commands::LayerRef;
use crate::surface::commands::execute_commands_streaming;
use crate::utils::run_copy_pipeline;
use crate::utils::supported_sample_count;
use crate::{Descriptors, Pipelines};
use chunk::{Chunk, CommandRenderer};
use ruffle_render::commands::CommandList;
use ruffle_render::pixel_bender_support::{ImageInputTexture, PixelBenderShaderArgument};
use ruffle_render::quality::StageQuality;
use std::sync::Arc;
use target::CommandTarget;
use tracing::instrument;
use wgpu_profiler::Scope;

use crate::surface::mask::MaskState;
use chunk::ChunkBlendMode;

#[derive(Debug)]
pub struct Surface {
    size: wgpu::Extent3d,
    quality: StageQuality,
    sample_count: u32,
    pipelines: Arc<Pipelines>,
    format: wgpu::TextureFormat,
}

impl Surface {
    pub fn new(
        descriptors: &Descriptors,
        quality: StageQuality,
        width: u32,
        height: u32,
        frame_buffer_format: wgpu::TextureFormat,
    ) -> Self {
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };

        let sample_count = supported_sample_count(
            &descriptors.adapter,
            quality.sample_count(),
            frame_buffer_format,
        );
        let pipelines = descriptors.pipelines(sample_count, frame_buffer_format);
        Self {
            size,
            quality,
            sample_count,
            pipelines,
            format: frame_buffer_format,
        }
    }

    /// Fast constructor that reuses a pre-cached `Arc<Pipelines>` without locking
    /// `Descriptors::pipelines` or re-querying adapter sample counts (hot path for CABs).
    pub fn with_pipelines(
        quality: StageQuality,
        sample_count: u32,
        width: u32,
        height: u32,
        frame_buffer_format: wgpu::TextureFormat,
        pipelines: Arc<Pipelines>,
    ) -> Self {
        Self {
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            quality,
            sample_count,
            pipelines,
            format: frame_buffer_format,
        }
    }

    #[expect(clippy::too_many_arguments)]
    #[instrument(level = "debug", skip_all)]
    pub fn draw_commands_and_copy_to<'encoder, 'global: 'encoder>(
        &self,
        frame_view: &wgpu::TextureView,
        render_target_mode: RenderTargetMode,
        descriptors: &'global Descriptors,
        staging_belt: &'global mut wgpu::util::StagingBelt,
        chunk_buffers: &'global mut ChunkBuffers,
        draw_encoder: &'encoder mut Scope<'global, wgpu::CommandEncoder>,
        meshes: &'global Vec<Mesh>,
        commands: CommandList,
        layer: LayerRef<'encoder>,
        texture_pool: &'global mut TexturePool,
    ) {
        let target = self.draw_commands(
            render_target_mode,
            descriptors,
            meshes,
            commands,
            staging_belt,
            chunk_buffers,
            draw_encoder,
            layer,
            texture_pool,
        );

        run_copy_pipeline(
            descriptors,
            self.format,
            frame_view,
            target.color_view(),
            1,
            draw_encoder,
        );
    }

    #[expect(clippy::too_many_arguments)]
    #[instrument(level = "debug", skip_all)]
    pub fn draw_commands<'encoder, 'global: 'encoder>(
        &self,
        render_target_mode: RenderTargetMode,
        descriptors: &'encoder Descriptors,
        meshes: &'encoder Vec<Mesh>,
        commands: CommandList,
        staging_belt: &'encoder mut wgpu::util::StagingBelt,
        chunk_buffers: &'encoder mut ChunkBuffers,
        draw_encoder: &'encoder mut Scope<'global, wgpu::CommandEncoder>,
        nearest_layer: LayerRef<'encoder>,
        texture_pool: &'encoder mut TexturePool,
    ) -> CommandTarget {
        let target = CommandTarget::new(
            descriptors,
            texture_pool,
            self.size,
            self.format,
            self.sample_count,
            render_target_mode,
            draw_encoder,
        );

        let mut mask_state = MaskState::empty();
        // Stream-execute chunks as they are produced so offscreen blend textures return to
        // `texture_pool` immediately before the next blend allocates — capping peak offscreen
        // blend VRAM to ~1 texture (8 MB) instead of 40+ simultaneous textures (320-960 MB).
        execute_commands_streaming(
            commands,
            &self.pipelines,
            &target,
            &mut mask_state,
            descriptors,
            staging_belt,
            chunk_buffers,
            draw_encoder,
            meshes,
            self.quality,
            nearest_layer,
            texture_pool,
        );

        // If commands emitted zero Chunk::Draws on a scissored clear target, still clear its rect.
        if let Some(r) = target.take_pending_scissor_clear() {
            let x0 = r.x_min.min(self.size.width);
            let y0 = r.y_min.min(self.size.height);
            let x1 = r.x_max.min(self.size.width);
            let y1 = r.y_max.min(self.size.height);
            if x1 > x0 && y1 > y0 {
                let mut clear_pass = draw_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: create_debug_label!("Empty scissored target clear").as_deref(),
                    color_attachments: &[target.color_attachments()],
                    ..Default::default()
                });
                clear_pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                clear_pass.set_pipeline(&self.pipelines.clear_rect);
                clear_pass.draw(0..3, 0..1);
            }
        }

        // If nothing happened, ensure it's cleared so we don't operate on garbage data
        target.ensure_cleared(draw_encoder);

        target
    }

    pub(crate) fn execute_chunk<'encoder, 'global: 'encoder>(
        pipelines: &Pipelines,
        target: &CommandTarget,
        mask_state: &mut MaskState,
        descriptors: &Descriptors,
        staging_belt: &mut wgpu::util::StagingBelt,
        chunk_buffers: &mut ChunkBuffers,
        draw_encoder: &mut Scope<'global, wgpu::CommandEncoder>,
        nearest_layer: LayerRef<'_>,
        texture_pool: &mut TexturePool,
        chunk: Chunk,
    ) {
        match chunk {
            Chunk::Draw {
                chunk,
                needs_stencil,
                chunk_buffer_builder,
            } => {
                chunk_buffer_builder.copy_to(
                    staging_belt,
                    &descriptors.device,
                    draw_encoder,
                    chunk_buffers,
                );
                let mut render_pass = draw_encoder.scoped_render_pass(
                    if needs_stencil {
                        "Chunked draw calls (with stencil)"
                    } else {
                        "Chunked draw calls (Stencilless)"
                    },
                    wgpu::RenderPassDescriptor {
                        color_attachments: &[target.color_attachments()],
                        depth_stencil_attachment: if needs_stencil {
                            target.stencil_attachment(descriptors, texture_pool)
                        } else {
                            None
                        },
                        ..Default::default()
                    },
                );
                // Inline scissored clear right inside the EXISTING draw render pass:
                // ZERO extra Vulkan render passes, ZERO extra barriers, ZERO full-screen 8 MB clear!
                if !needs_stencil
                    && let Some(r) = target.take_pending_scissor_clear()
                {
                    let x0 = r.x_min.min(target.width());
                    let y0 = r.y_min.min(target.height());
                    let x1 = r.x_max.min(target.width());
                    let y1 = r.y_max.min(target.height());
                    if x1 > x0 && y1 > y0 {
                        render_pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                        render_pass.set_pipeline(&pipelines.clear_rect);
                        render_pass.draw(0..3, 0..1);
                        render_pass.set_scissor_rect(0, 0, target.width(), target.height());
                    }
                }
                render_pass.set_bind_group(0, target.globals().bind_group(), &[]);
                render_pass.set_bind_group(1, &chunk_buffers.bind_group, &[]);
                let mut renderer = CommandRenderer::new(
                    pipelines,
                    chunk_buffers,
                    mask_state,
                    needs_stencil,
                );

                if crate::perf_xray_timing_enabled() {
                    crate::SUBMIT_CHUNKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    crate::SUBMIT_DRAW_CMDS
                        .fetch_add(chunk.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    let (mut nt, mut nc, mut ng) = (0u64, 0u64, 0u64);
                    for cmd in &chunk {
                        match cmd {
                            chunk::DrawCommand::RenderTexture { .. } => nt += 1,
                            chunk::DrawCommand::DrawColor { .. } => nc += 1,
                            chunk::DrawCommand::RenderGradient { .. } => ng += 1,
                            _ => {}
                        }
                    }
                    crate::SUBMIT_DRAWS_TEX.fetch_add(nt, std::sync::atomic::Ordering::Relaxed);
                    crate::SUBMIT_DRAWS_COL.fetch_add(nc, std::sync::atomic::Ordering::Relaxed);
                    crate::SUBMIT_DRAWS_GRD.fetch_add(ng, std::sync::atomic::Ordering::Relaxed);
                }
                for command in &chunk {
                    #[cfg(any(feature = "profile-with-tracy", feature = "render_debug_labels"))]
                    renderer.execute(&mut render_pass.scope(command.name()), command);
                    #[cfg(not(any(feature = "profile-with-tracy", feature = "render_debug_labels")))]
                    renderer.execute(&mut render_pass, command);
                }
            }
            Chunk::Blend {
                texture,
                blend_mode: ChunkBlendMode::Shader(shader),
                needs_stencil,
                bounds: _,
            } => {
                assert!(!needs_stencil, "Shader blend mode not implemented in masks");
                let parent_blend_buffer =
                    target.update_blend_buffer(descriptors, texture_pool, draw_encoder);
                run_pixelbender_shader_impl(
                    descriptors,
                    shader,
                    ShaderMode::Filter,
                    &[
                        PixelBenderShaderArgument::ImageInput {
                            index: 0,
                            channels: 0xFF,
                            name: "background".to_string(),
                            texture: Some(ImageInputTexture::TextureRef(
                                parent_blend_buffer.texture(),
                            )),
                        },
                        PixelBenderShaderArgument::ImageInput {
                            index: 1,
                            channels: 0xff,
                            name: "foreground".to_string(),
                            texture: Some(ImageInputTexture::TextureRef(texture.texture())),
                        },
                    ],
                    parent_blend_buffer.texture(),
                    draw_encoder,
                    target.color_attachments(),
                    target.sample_count(),
                    &FilterSource::for_entire_texture(texture.texture()),
                )
                .expect("Failed to run PixelBender blend mode");
            }
            Chunk::Blend {
                texture,
                blend_mode: ChunkBlendMode::Complex(blend_mode),
                needs_stencil,
                bounds,
            } => {
                let parent = match blend_mode {
                    ComplexBlend::Alpha | ComplexBlend::Erase => match nearest_layer {
                        LayerRef::None => {
                            // An Alpha or Erase with no Layer above it should be ignored
                            return;
                        }
                        LayerRef::Current => target,
                        LayerRef::Parent(layer) => layer,
                    },
                    _ => target,
                };

                let parent_blend_buffer =
                    parent.update_blend_buffer_rect(descriptors, texture_pool, draw_encoder, bounds);
                let bg_id = parent_blend_buffer.id();
                let bg_view = parent_blend_buffer.view();
                let fg_id = texture.pool_id();
                let fg_view = texture.view();

                let blend_bind_group = texture_pool.get_complex_blend_bind_group(
                    descriptors,
                    bg_id,
                    bg_view,
                    fg_id,
                    fg_view,
                );

                let mut render_pass =
                    draw_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: create_debug_label!(
                            "Complex blend {:?} {}",
                            blend_mode,
                            if needs_stencil {
                                "(with stencil)"
                            } else {
                                "(Stencilless)"
                            }
                        )
                        .as_deref(),
                        color_attachments: &[target.color_attachments()],
                        depth_stencil_attachment: if needs_stencil {
                            target.stencil_attachment(descriptors, texture_pool)
                        } else {
                            None
                        },
                        ..Default::default()
                    });
                if let Some(r) = bounds {
                    let x0 = r.x_min.min(target.width());
                    let y0 = r.y_min.min(target.height());
                    let x1 = r.x_max.min(target.width());
                    let y1 = r.y_max.min(target.height());
                    if x1 <= x0 || y1 <= y0 {
                        return;
                    }
                    render_pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                }
                // Inline scissored clear right inside the EXISTING draw render pass:
                // ZERO extra Vulkan render passes, ZERO extra barriers, ZERO full-screen 8 MB clear!
                if !needs_stencil
                    && let Some(r) = target.take_pending_scissor_clear()
                {
                    let x0 = r.x_min.min(target.width());
                    let y0 = r.y_min.min(target.height());
                    let x1 = r.x_max.min(target.width());
                    let y1 = r.y_max.min(target.height());
                    if x1 > x0 && y1 > y0 {
                        render_pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                        render_pass.set_pipeline(&pipelines.clear_rect);
                        render_pass.draw(0..3, 0..1);
                        render_pass.set_scissor_rect(0, 0, target.width(), target.height());
                    }
                }
                render_pass.set_bind_group(0, target.globals().bind_group(), &[]);

                if needs_stencil {
                    mask_state.apply_stencil_reference(&mut render_pass);
                    render_pass.set_pipeline(
                        pipelines.complex_blends[blend_mode].pipeline_for(mask_state.mode),
                    );
                } else {
                    render_pass.set_pipeline(
                        pipelines.complex_blends[blend_mode].stencilless_pipeline(),
                    );
                }

                render_pass.set_bind_group(2, &blend_bind_group, &[]);

                render_pass.set_vertex_buffer(
                    0,
                    descriptors
                        .quad
                        .vertex_buffer
                        .slice(descriptors.quad.vertices_pos.clone()),
                );
                render_pass.set_index_buffer(
                    descriptors.quad.index_buffer.slice(..),
                    wgpu::IndexFormat::Uint32,
                );

                render_pass.draw_indexed(descriptors.quad.indices_quad.clone(), 0, 0..1);
            }
        }
    }

    pub fn quality(&self) -> StageQuality {
        self.quality
    }

    pub fn sample_count(&self) -> u32 {
        self.sample_count
    }

    pub fn size(&self) -> wgpu::Extent3d {
        self.size
    }
}
