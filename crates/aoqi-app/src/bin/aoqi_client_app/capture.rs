//! Full composite window PNG capture over a `COPY_SRC | RENDER_ATTACHMENT`
//! offscreen `wgpu::Texture` matching the active `egui_wgpu::Renderer` format.
//!
//! Works reliably in both interactive desktop windows and occluded/headless
//! visual QA runs (`--smoke-screenshot`).

use std::path::Path;

use anyhow::{anyhow, Context};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use ruffle_render_wgpu::utils::BufferDimensions;

/// Renders the exact composite `egui` UI + embedded Flash stage texture into an
/// offscreen `wgpu::Texture`, copies it back to CPU RAM, converts BGRA->RGBA if
/// needed, encodes a lossless PNG, and writes it to `save_path`.
#[allow(clippy::too_many_arguments)]
pub fn capture_composite_png(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    egui_renderer: &mut egui_wgpu::Renderer,
    target_format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    clipped_primitives: &[egui::ClippedPrimitive],
    screen_descriptor: &egui_wgpu::ScreenDescriptor,
    save_path: &Path,
) -> anyhow::Result<(u32, u32, usize)> {
    let max_dim = device.limits().max_texture_dimension_2d.max(1);
    let width = width.clamp(1, max_dim);
    let height = height.clamp(1, max_dim);

    let capture_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("aoqi composite capture texture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: target_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let capture_view = capture_texture.create_view(&wgpu::TextureViewDescriptor::default());

    let dims = BufferDimensions::new(width as usize, height as usize, target_format);
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("aoqi composite capture staging"),
        size: dims.size(),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("aoqi composite capture encoder"),
    });

    let mut command_buffers = egui_renderer.update_buffers(
        device,
        queue,
        &mut encoder,
        clipped_primitives,
        screen_descriptor,
    );

    {
        let mut render_pass = encoder
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("aoqi composite capture pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &capture_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.04,
                            g: 0.07,
                            b: 0.12,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                ..Default::default()
            })
            .forget_lifetime();

        egui_renderer.render(&mut render_pass, clipped_primitives, screen_descriptor);
    }

    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &capture_texture,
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

    command_buffers.push(encoder.finish());
    let submission = queue.submit(command_buffers);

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
        .map_err(|e| anyhow!("wgpu device poll failed during composite capture: {e:?}"))?;

    rx.recv()
        .context("composite capture buffer map channel closed")?
        .map_err(|e| anyhow!("failed to map composite capture buffer: {e:?}"))?;

    let mut rgba = Vec::with_capacity(dims.height * dims.unpadded_bytes_per_row);
    {
        let mapped = slice
            .get_mapped_range()
            .map_err(|e| anyhow!("failed to read mapped composite buffer: {e:?}"))?;
        for row in mapped.chunks(dims.padded_bytes_per_row as usize) {
            rgba.extend_from_slice(&row[..dims.unpadded_bytes_per_row]);
        }
    }
    staging.unmap();

    let is_bgra = matches!(
        target_format,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
    );
    for px in rgba.chunks_exact_mut(4) {
        if is_bgra {
            px.swap(0, 2);
        }
        px[3] = 255;
    }

    let mut png_bytes = Vec::new();
    let png_encoder = PngEncoder::new(&mut png_bytes);
    png_encoder
        .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
        .context("failed to encode composite screenshot PNG")?;

    if let Some(parent) = save_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create screenshot directory {}", parent.display())
            })?;
        }
    }
    std::fs::write(save_path, &png_bytes).with_context(|| {
        format!(
            "failed to write composite screenshot PNG to {}",
            save_path.display()
        )
    })?;

    Ok((width, height, png_bytes.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_png_preserves_toolbar_and_stage_colors_across_padded_rows() {
        let (gpu, _, _, _) = aoqi_engine::select_wgpu_descriptors(
            aoqi_protocol::GraphicsBackendPref::Software,
            true,
            None,
        )
        .expect("wgpu capture adapter");
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let mut renderer = egui_wgpu::Renderer::new(&gpu.device, format, Default::default());
        // 201 RGBA pixels is deliberately not a multiple of the copy-row alignment.
        let size = egui::vec2(201.0, 126.0);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(input, |ui| {
            let bounds = ui.max_rect();
            ui.painter().rect_filled(bounds, 0, egui::Color32::BLUE);
            let toolbar =
                egui::Rect::from_min_size(bounds.min, egui::vec2(size.x, aoqi_ui::TOPBAR_HEIGHT));
            ui.painter().rect_filled(toolbar, 0, egui::Color32::RED);
        });
        for (id, deltas) in output.textures_delta.set.drain() {
            for delta in deltas {
                renderer.update_texture(&gpu.device, &gpu.queue, id, &delta);
            }
        }
        let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [201, 126],
            pixels_per_point: output.pixels_per_point,
        };
        let path = std::env::temp_dir().join(format!("aoqi-composite-{}.png", std::process::id()));
        let (w, h, bytes) = capture_composite_png(
            &gpu.device,
            &gpu.queue,
            &mut renderer,
            format,
            201,
            126,
            &primitives,
            &screen,
            &path,
        )
        .expect("capture composed window");
        let png = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!((w, h, bytes), (201, 126, png.len()));
        let image = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(image.dimensions(), (201, 126));
        assert_eq!(image.get_pixel(100, 16).0, [255, 0, 0, 255]);
        assert_eq!(image.get_pixel(198, 123).0, [0, 0, 255, 255]);
    }
}
