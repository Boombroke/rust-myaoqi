use crate::bitmap::BitmapSource;
use crate::shape_utils::{DistilledShape, DrawCommand, DrawPath, GradientType};
use indexmap::IndexSet;
use lyon::path::Path;
use lyon::tessellation::{
    self, FillTessellator, FillVertex, StrokeTessellator, StrokeVertex, StrokeVertexConstructor,
    geometry_builder::{BuffersBuilder, FillVertexConstructor, VertexBuffers},
};
use lyon::tessellation::{FillOptions, StrokeOptions};
use swf::GradientRecord;
use tracing::instrument;

pub struct ShapeTessellator {
    fill_tess: FillTessellator,
    stroke_tess: StrokeTessellator,
    mesh: Vec<Draw>,
    gradients: IndexSet<Gradient>,
    lyon_mesh: VertexBuffers<Vertex, u32>,
    mask_index_count: Option<u32>,
    is_stroke: bool,
}

const TESSELLATION_EPSILON: f32 = 0.0000001;

impl ShapeTessellator {
    pub fn new() -> Self {
        Self {
            fill_tess: FillTessellator::new(),
            stroke_tess: StrokeTessellator::new(),
            mesh: Vec::new(),
            gradients: IndexSet::new(),
            lyon_mesh: VertexBuffers::new(),
            mask_index_count: None,
            is_stroke: false,
        }
    }

    #[instrument(level = "debug", skip_all)]
    pub fn tessellate_shape(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
    ) -> Mesh {
        self.tessellate_shape_with_scale(shape, bitmap_source, 1.0)
    }

    #[instrument(level = "debug", skip_all)]
    pub fn tessellate_shape_with_scale(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
        scale: f32,
    ) -> Mesh {
        self.mesh = Vec::new();
        self.gradients = IndexSet::new();
        self.lyon_mesh = VertexBuffers::new();

        for path in shape.paths {
            let (fill_style, lyon_path, next_is_stroke) = match &path {
                DrawPath::Fill {
                    style,
                    commands,
                    winding_rule: _,
                } => (
                    style.as_ref(),
                    ruffle_path_to_lyon_path(commands, true),
                    false,
                ),
                DrawPath::Stroke {
                    style,
                    commands,
                    is_closed,
                } => (
                    style.fill_style(),
                    ruffle_path_to_lyon_path(commands, *is_closed),
                    true,
                ),
            };

            let (draw, color, needs_flush) = match fill_style {
                swf::FillStyle::Color(color) => (DrawType::Color, *color, false),
                swf::FillStyle::LinearGradient(gradient) => {
                    let uniform =
                        swf_gradient_to_uniforms(GradientType::Linear, gradient, swf::Fixed8::ZERO);
                    let (gradient_index, _) = self.gradients.insert_full(uniform);

                    (
                        DrawType::Gradient {
                            matrix: swf_to_gl_matrix(gradient.matrix.into()),
                            gradient: gradient_index,
                        },
                        swf::Color::WHITE,
                        true,
                    )
                }
                swf::FillStyle::RadialGradient(gradient) => {
                    let uniform =
                        swf_gradient_to_uniforms(GradientType::Radial, gradient, swf::Fixed8::ZERO);
                    let (gradient_index, _) = self.gradients.insert_full(uniform);
                    (
                        DrawType::Gradient {
                            matrix: swf_to_gl_matrix(gradient.matrix.into()),
                            gradient: gradient_index,
                        },
                        swf::Color::WHITE,
                        true,
                    )
                }
                swf::FillStyle::FocalGradient {
                    gradient,
                    focal_point,
                } => {
                    let uniform =
                        swf_gradient_to_uniforms(GradientType::Focal, gradient, *focal_point);
                    let (gradient_index, _) = self.gradients.insert_full(uniform);
                    (
                        DrawType::Gradient {
                            matrix: swf_to_gl_matrix(gradient.matrix.into()),
                            gradient: gradient_index,
                        },
                        swf::Color::WHITE,
                        true,
                    )
                }
                swf::FillStyle::Bitmap {
                    id,
                    matrix,
                    is_smoothed,
                    is_repeating,
                } => {
                    if let Some(bitmap) = bitmap_source.bitmap_size(*id) {
                        (
                            DrawType::Bitmap(Bitmap {
                                matrix: swf_bitmap_to_gl_matrix(
                                    (*matrix).into(),
                                    bitmap.width,
                                    bitmap.height,
                                ),
                                bitmap_id: *id,
                                is_smoothed: *is_smoothed,
                                is_repeating: *is_repeating,
                            }),
                            swf::Color::WHITE,
                            true,
                        )
                    } else {
                        // Missing bitmap -- incorrect character ID in SWF?
                        continue;
                    }
                }
            };

            if needs_flush || (self.is_stroke && !next_is_stroke) {
                // We flush separate draw calls in these cases:
                // * Non-solid color fills which require their own shader.
                // * Strokes followed by fills, because strokes need to be omitted
                //   when using this shape as a mask.
                self.flush_draw(DrawType::Color);
            } else if !self.is_stroke && next_is_stroke {
                // Bake solid color fills followed by strokes into a single draw call, and adjust
                // the index count to omit the strokes when rendering this shape as a mask.
                assert!(self.mask_index_count.is_none());
                self.mask_index_count = Some(self.lyon_mesh.indices.len() as u32);
            }
            self.is_stroke = next_is_stroke;

            let mut buffers_builder =
                BuffersBuilder::new(&mut self.lyon_mesh, RuffleVertexCtor { color });
            let result = match path {
                DrawPath::Fill { winding_rule, .. } => {
                    // Larger scales require more precise tessellation to avoid artifacts
                    let tolerance = FillOptions::DEFAULT_TOLERANCE / scale;
                    self.fill_tess.tessellate_path(
                        &lyon_path,
                        &FillOptions::default()
                            .with_fill_rule(winding_rule.into())
                            .with_tolerance(tolerance),
                        &mut buffers_builder,
                    )
                }
                DrawPath::Stroke { style, .. } => {
                    // This calculation ensures that hairline strokes are rendered with
                    // a minimum width of 1 pixel, while still allowing for proper scaling
                    let width = style.width().to_pixels() as f32;
                    let min_screen_width = if f32::abs(scale) > TESSELLATION_EPSILON {
                        1.0 / scale
                    } else {
                        1.0
                    };
                    let width = width.max(min_screen_width);

                    // Larger scales require more precise tessellation to avoid artifacts
                    let tolerance = StrokeOptions::DEFAULT_TOLERANCE / scale;
                    let mut stroke_options = StrokeOptions::default()
                        .with_line_width(width)
                        .with_tolerance(tolerance)
                        .with_start_cap(match style.start_cap() {
                            swf::LineCapStyle::None => tessellation::LineCap::Butt,
                            swf::LineCapStyle::Round => tessellation::LineCap::Round,
                            swf::LineCapStyle::Square => tessellation::LineCap::Square,
                        })
                        .with_end_cap(match style.end_cap() {
                            swf::LineCapStyle::None => tessellation::LineCap::Butt,
                            swf::LineCapStyle::Round => tessellation::LineCap::Round,
                            swf::LineCapStyle::Square => tessellation::LineCap::Square,
                        });

                    let line_join = match style.join_style() {
                        swf::LineJoinStyle::Round => tessellation::LineJoin::Round,
                        swf::LineJoinStyle::Bevel => tessellation::LineJoin::Bevel,
                        swf::LineJoinStyle::Miter(limit) => {
                            // Avoid lyon assert with small miter limits.
                            let limit = limit.to_f32();
                            if limit >= StrokeOptions::MINIMUM_MITER_LIMIT {
                                stroke_options = stroke_options.with_miter_limit(limit);
                                tessellation::LineJoin::MiterClip
                            } else {
                                tessellation::LineJoin::Bevel
                            }
                        }
                    };
                    stroke_options = stroke_options.with_line_join(line_join);
                    self.stroke_tess.tessellate_path(
                        &lyon_path,
                        &stroke_options,
                        &mut buffers_builder,
                    )
                }
            };
            match result {
                Ok(_) => {
                    if needs_flush {
                        // Non-solid color fills are isolated draw calls; flush immediately.
                        self.flush_draw(draw);
                    }
                }
                Err(e) => {
                    // This may simply be a degenerate path.
                    tracing::error!("Tessellation failure: {:?}", e);
                }
            }
        }

        // Flush the final pending draw.
        self.flush_draw(DrawType::Color);

        self.lyon_mesh = VertexBuffers::new();
        Mesh {
            draws: std::mem::take(&mut self.mesh),
            gradients: std::mem::take(&mut self.gradients).into_iter().collect(),
        }
    }

    fn flush_draw(&mut self, draw: DrawType) {
        if self.lyon_mesh.vertices.is_empty() || self.lyon_mesh.indices.len() < 3 {
            // Ignore degenerate fills
            self.lyon_mesh = VertexBuffers::new();
            self.mask_index_count = None;
            return;
        }
        let draw_mesh = std::mem::replace(&mut self.lyon_mesh, VertexBuffers::new());
        self.mesh.push(Draw {
            draw_type: draw,
            mask_index_count: self
                .mask_index_count
                .unwrap_or(draw_mesh.indices.len() as u32),
            vertices: draw_mesh.vertices,
            indices: draw_mesh.indices,
        });
        self.mask_index_count = None;
    }
}

impl Default for ShapeTessellator {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Mesh {
    pub draws: Vec<Draw>,
    pub gradients: Vec<Gradient>,
}

pub struct Draw {
    pub draw_type: DrawType,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub mask_index_count: u32,
}

pub enum DrawType {
    Color,
    Gradient {
        matrix: [[f32; 3]; 3],
        gradient: usize,
    },
    Bitmap(Bitmap),
}

impl DrawType {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Color => "Color",
            Self::Gradient { .. } => "Gradient",
            Self::Bitmap { .. } => "Bitmap",
        }
    }
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub struct Gradient {
    pub gradient_type: GradientType,
    pub repeat_mode: swf::GradientSpread,
    pub focal_point: swf::Fixed8,
    pub interpolation: swf::GradientInterpolation,
    pub records: Vec<GradientRecord>,
}

#[derive(Clone, Debug)]
pub struct Vertex {
    pub x: f32,
    pub y: f32,
    pub color: swf::Color,
}

#[derive(Clone, Debug)]
pub struct Bitmap {
    pub matrix: [[f32; 3]; 3],
    pub bitmap_id: u16,
    pub is_smoothed: bool,
    pub is_repeating: bool,
}

#[expect(clippy::many_single_char_names)]
fn swf_to_gl_matrix(m: crate::matrix::Matrix) -> [[f32; 3]; 3] {
    let tx = m.tx.get() as f32;
    let ty = m.ty.get() as f32;
    let det = m.a * m.d - m.c * m.b;
    let mut a = m.d / det;
    let mut b = -m.c / det;
    let mut c = -(tx * m.d - m.c * ty) / det;
    let mut d = -m.b / det;
    let mut e = m.a / det;
    let mut f = (tx * m.b - m.a * ty) / det;

    a *= 20.0 / 32768.0;
    b *= 20.0 / 32768.0;
    d *= 20.0 / 32768.0;
    e *= 20.0 / 32768.0;

    c /= 32768.0;
    f /= 32768.0;
    c += 0.5;
    f += 0.5;
    [[a, d, 0.0], [b, e, 0.0], [c, f, 1.0]]
}

#[expect(clippy::many_single_char_names)]
fn swf_bitmap_to_gl_matrix(
    m: crate::matrix::Matrix,
    bitmap_width: u32,
    bitmap_height: u32,
) -> [[f32; 3]; 3] {
    let bitmap_width = bitmap_width as f32;
    let bitmap_height = bitmap_height as f32;

    let tx = m.tx.get() as f32;
    let ty = m.ty.get() as f32;
    let det = m.a * m.d - m.c * m.b;
    let mut a = m.d / det;
    let mut b = -m.c / det;
    let mut c = -(tx * m.d - m.c * ty) / det;
    let mut d = -m.b / det;
    let mut e = m.a / det;
    let mut f = (tx * m.b - m.a * ty) / det;

    a *= 20.0 / bitmap_width;
    b *= 20.0 / bitmap_width;
    d *= 20.0 / bitmap_height;
    e *= 20.0 / bitmap_height;

    c /= bitmap_width;
    f /= bitmap_height;

    [[a, d, 0.0], [b, e, 0.0], [c, f, 1.0]]
}

fn ruffle_path_to_lyon_path(commands: &[DrawCommand], is_closed: bool) -> Path {
    fn point(point: swf::Point<swf::Twips>) -> lyon::math::Point {
        lyon::math::Point::new(point.x.to_pixels() as f32, point.y.to_pixels() as f32)
    }

    let mut builder = Path::builder();
    let mut cursor = Some(swf::Point::ZERO);
    for command in commands {
        match command {
            DrawCommand::MoveTo(move_to) => {
                if cursor.is_none() {
                    builder.end(false);
                }
                cursor = Some(*move_to);
            }
            DrawCommand::LineTo(line_to) => {
                if let Some(cursor) = cursor.take() {
                    builder.begin(point(cursor));
                }
                builder.line_to(point(*line_to));
            }
            DrawCommand::QuadraticCurveTo { control, anchor } => {
                if let Some(cursor) = cursor.take() {
                    builder.begin(point(cursor));
                }
                builder.quadratic_bezier_to(point(*control), point(*anchor));
            }
            DrawCommand::CubicCurveTo {
                control_a,
                control_b,
                anchor,
            } => {
                if let Some(cursor) = cursor.take() {
                    builder.begin(point(cursor));
                }
                builder.cubic_bezier_to(point(*control_a), point(*control_b), point(*anchor));
            }
        }
    }

    if cursor.is_none() {
        if is_closed {
            builder.close();
        } else {
            builder.end(false);
        }
    }

    builder.build()
}

/// Converts a gradient to the uniforms used by the shader.
fn swf_gradient_to_uniforms(
    gradient_type: GradientType,
    gradient: &swf::Gradient,
    focal_point: swf::Fixed8,
) -> Gradient {
    Gradient {
        records: gradient.records.clone(),
        gradient_type,
        repeat_mode: gradient.spread,
        focal_point,
        interpolation: gradient.interpolation,
    }
}

struct RuffleVertexCtor {
    color: swf::Color,
}

impl FillVertexConstructor<Vertex> for RuffleVertexCtor {
    fn new_vertex(&mut self, vertex: FillVertex) -> Vertex {
        Vertex {
            x: vertex.position().x,
            y: vertex.position().y,
            color: self.color,
        }
    }
}

impl StrokeVertexConstructor<Vertex> for RuffleVertexCtor {
    fn new_vertex(&mut self, vertex: StrokeVertex) -> Vertex {
        Vertex {
            x: vertex.position().x,
            y: vertex.position().y,
            color: self.color,
        }
    }
}

/// Computes a fast collision-resistant 128-bit content hash for a `DistilledShape` at a quantized
/// scale (including any referenced bitmap fill dimensions so UV matrices remain 100% exact).
pub fn hash_distilled_shape(
    shape: &DistilledShape<'_>,
    bitmap_source: &dyn BitmapSource,
    scale: f32,
) -> (u64, u64) {
    struct Hasher128 {
        h1: u64,
        h2: u64,
    }
    impl Hasher128 {
        fn new() -> Self {
            Self {
                h1: 0xcbf29ce484222325,
                h2: 0x84222325cbf29ce4,
            }
        }
        #[inline]
        fn u64(&mut self, v: u64) {
            self.h1 ^= v;
            self.h1 = self.h1.wrapping_mul(0x100000001b3);
            self.h2 = self.h2.wrapping_add(v ^ (v >> 33));
            self.h2 = self.h2.wrapping_mul(0xff51afd7ed558ccd);
        }
        #[inline]
        fn i32(&mut self, v: i32) {
            self.u64(v as u32 as u64);
        }
        #[inline]
        fn f32(&mut self, v: f32) {
            self.u64(v.to_bits() as u64);
        }
        #[inline]
        fn matrix(&mut self, m: &swf::Matrix) {
            self.i32(m.a.get());
            self.i32(m.b.get());
            self.i32(m.c.get());
            self.i32(m.d.get());
            self.i32(m.tx.get());
            self.i32(m.ty.get());
        }
        #[inline]
        fn gradient(&mut self, g: &swf::Gradient) {
            self.matrix(&g.matrix);
            self.u64(g.spread as u64);
            self.u64(g.interpolation as u64);
            self.u64(g.records.len() as u64);
            for r in &g.records {
                let c = r.color;
                self.u64(
                    ((r.ratio as u64) << 32)
                        | ((c.r as u64) << 24)
                        | ((c.g as u64) << 16)
                        | ((c.b as u64) << 8)
                        | (c.a as u64),
                );
            }
        }
        #[inline]
        fn fill_style(&mut self, s: &swf::FillStyle, bitmap_source: &dyn BitmapSource) {
            match s {
                swf::FillStyle::Color(c) => {
                    self.u64(1);
                    self.u64(
                        ((c.r as u64) << 24)
                            | ((c.g as u64) << 16)
                            | ((c.b as u64) << 8)
                            | (c.a as u64),
                    );
                }
                swf::FillStyle::LinearGradient(g) => {
                    self.u64(2);
                    self.gradient(g);
                }
                swf::FillStyle::RadialGradient(g) => {
                    self.u64(3);
                    self.gradient(g);
                }
                swf::FillStyle::FocalGradient {
                    gradient,
                    focal_point,
                } => {
                    self.u64(4);
                    self.i32(focal_point.get() as i32);
                    self.gradient(gradient);
                }
                swf::FillStyle::Bitmap {
                    id,
                    matrix,
                    is_smoothed,
                    is_repeating,
                } => {
                    self.u64(5);
                    self.u64(*id as u64);
                    self.matrix(matrix);
                    self.u64(((*is_smoothed as u64) << 1) | (*is_repeating as u64));
                    if let Some(sz) = bitmap_source.bitmap_size(*id) {
                        self.u64(((sz.width as u64) << 32) | (sz.height as u64));
                    } else {
                        self.u64(u64::MAX);
                    }
                }
            }
        }
        #[inline]
        fn commands(&mut self, cmds: &[DrawCommand]) {
            self.u64(cmds.len() as u64);
            for cmd in cmds {
                match cmd {
                    DrawCommand::MoveTo(p) => {
                        self.u64(1);
                        self.i32(p.x.get());
                        self.i32(p.y.get());
                    }
                    DrawCommand::LineTo(p) => {
                        self.u64(2);
                        self.i32(p.x.get());
                        self.i32(p.y.get());
                    }
                    DrawCommand::QuadraticCurveTo { control, anchor } => {
                        self.u64(3);
                        self.i32(control.x.get());
                        self.i32(control.y.get());
                        self.i32(anchor.x.get());
                        self.i32(anchor.y.get());
                    }
                    DrawCommand::CubicCurveTo {
                        control_a,
                        control_b,
                        anchor,
                    } => {
                        self.u64(4);
                        self.i32(control_a.x.get());
                        self.i32(control_a.y.get());
                        self.i32(control_b.x.get());
                        self.i32(control_b.y.get());
                        self.i32(anchor.x.get());
                        self.i32(anchor.y.get());
                    }
                }
            }
        }
    }

    let mut h = Hasher128::new();
    h.f32((scale * 100.0).round() / 100.0);
    h.u64(shape.paths.len() as u64);
    for path in &shape.paths {
        match path {
            DrawPath::Fill {
                style,
                commands,
                winding_rule,
            } => {
                h.u64(10);
                h.u64(*winding_rule as u64);
                h.fill_style(style.as_ref(), bitmap_source);
                h.commands(commands);
            }
            DrawPath::Stroke {
                style,
                is_closed,
                commands,
            } => {
                h.u64(20);
                h.u64(*is_closed as u64);
                h.i32(style.width().get());
                h.u64(style.start_cap() as u64);
                h.u64(style.end_cap() as u64);
                match style.join_style() {
                    swf::LineJoinStyle::Round => h.u64(1),
                    swf::LineJoinStyle::Bevel => h.u64(2),
                    swf::LineJoinStyle::Miter(limit) => {
                        h.u64(3);
                        h.i32(limit.get() as i32);
                    }
                }
                h.u64(
                    ((style.allow_scale_x() as u64) << 2)
                        | ((style.allow_scale_y() as u64) << 1)
                        | (style.allow_close() as u64),
                );
                h.fill_style(style.fill_style(), bitmap_source);
                h.commands(commands);
            }
        }
    }
    h.h1 ^= h.h1 >> 33;
    h.h2 ^= h.h2 >> 33;
    (h.h1, h.h2)
}

impl Mesh {
    pub fn total_vertices(&self) -> usize {
        self.draws.iter().map(|d| d.vertices.len()).sum()
    }

    pub fn to_cache_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.total_vertices() * 16);
        out.extend_from_slice(b"MSHC0001");
        out.extend_from_slice(&(self.gradients.len() as u32).to_le_bytes());
        for g in &self.gradients {
            out.push(match g.gradient_type {
                GradientType::Linear => 0,
                GradientType::Radial => 1,
                GradientType::Focal => 2,
            });
            out.push(match g.repeat_mode {
                swf::GradientSpread::Pad => 0,
                swf::GradientSpread::Reflect => 1,
                swf::GradientSpread::Repeat => 2,
            });
            out.push(match g.interpolation {
                swf::GradientInterpolation::Rgb => 0,
                swf::GradientInterpolation::LinearRgb => 1,
            });
            out.push(0);
            out.extend_from_slice(&g.focal_point.get().to_le_bytes());
            out.extend_from_slice(&(g.records.len() as u32).to_le_bytes());
            for r in &g.records {
                out.push(r.ratio);
                out.push(r.color.r);
                out.push(r.color.g);
                out.push(r.color.b);
                out.push(r.color.a);
            }
        }
        out.extend_from_slice(&(self.draws.len() as u32).to_le_bytes());
        for d in &self.draws {
            match &d.draw_type {
                DrawType::Color => out.push(0),
                DrawType::Gradient { matrix, gradient } => {
                    out.push(1);
                    for row in matrix {
                        for &v in row {
                            out.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                    out.extend_from_slice(&(*gradient as u32).to_le_bytes());
                }
                DrawType::Bitmap(b) => {
                    out.push(2);
                    for row in &b.matrix {
                        for &v in row {
                            out.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                    out.extend_from_slice(&b.bitmap_id.to_le_bytes());
                    out.push(b.is_smoothed as u8);
                    out.push(b.is_repeating as u8);
                }
            }
            out.extend_from_slice(&d.mask_index_count.to_le_bytes());
            out.extend_from_slice(&(d.vertices.len() as u32).to_le_bytes());
            for v in &d.vertices {
                out.extend_from_slice(&v.x.to_le_bytes());
                out.extend_from_slice(&v.y.to_le_bytes());
                out.push(v.color.r);
                out.push(v.color.g);
                out.push(v.color.b);
                out.push(v.color.a);
            }
            out.extend_from_slice(&(d.indices.len() as u32).to_le_bytes());
            for &idx in &d.indices {
                out.extend_from_slice(&idx.to_le_bytes());
            }
        }
        out
    }

    pub fn from_cache_bytes(mut bytes: &[u8]) -> Option<Self> {
        fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            if b.len() < n {
                return None;
            }
            let (head, tail) = b.split_at(n);
            *b = tail;
            Some(head)
        }
        let take_u8 = |b: &mut &[u8]| -> Option<u8> { Some(take(b, 1)?[0]) };
        let take_u16 = |b: &mut &[u8]| -> Option<u16> {
            Some(u16::from_le_bytes(take(b, 2)?.try_into().ok()?))
        };
        let take_i16 = |b: &mut &[u8]| -> Option<i16> {
            Some(i16::from_le_bytes(take(b, 2)?.try_into().ok()?))
        };
        let take_u32 = |b: &mut &[u8]| -> Option<u32> {
            Some(u32::from_le_bytes(take(b, 4)?.try_into().ok()?))
        };
        let take_f32 = |b: &mut &[u8]| -> Option<f32> {
            Some(f32::from_le_bytes(take(b, 4)?.try_into().ok()?))
        };

        if take(&mut bytes, 8)? != b"MSHC0001" {
            return None;
        }
        let grad_len = take_u32(&mut bytes)? as usize;
        if grad_len > 4096 {
            return None;
        }
        let mut gradients = Vec::with_capacity(grad_len);
        for _ in 0..grad_len {
            let gradient_type = match take_u8(&mut bytes)? {
                0 => GradientType::Linear,
                1 => GradientType::Radial,
                2 => GradientType::Focal,
                _ => return None,
            };
            let repeat_mode = match take_u8(&mut bytes)? {
                0 => swf::GradientSpread::Pad,
                1 => swf::GradientSpread::Reflect,
                2 => swf::GradientSpread::Repeat,
                _ => return None,
            };
            let interpolation = match take_u8(&mut bytes)? {
                0 => swf::GradientInterpolation::Rgb,
                1 => swf::GradientInterpolation::LinearRgb,
                _ => return None,
            };
            let _pad = take_u8(&mut bytes)?;
            let focal_point = swf::Fixed8::from_bits(take_i16(&mut bytes)?);
            let rec_len = take_u32(&mut bytes)? as usize;
            if rec_len > 256 {
                return None;
            }
            let mut records = Vec::with_capacity(rec_len);
            for _ in 0..rec_len {
                let ratio = take_u8(&mut bytes)?;
                let r = take_u8(&mut bytes)?;
                let g = take_u8(&mut bytes)?;
                let b = take_u8(&mut bytes)?;
                let a = take_u8(&mut bytes)?;
                records.push(GradientRecord {
                    ratio,
                    color: swf::Color { r, g, b, a },
                });
            }
            gradients.push(Gradient {
                gradient_type,
                repeat_mode,
                focal_point,
                interpolation,
                records,
            });
        }

        let draw_len = take_u32(&mut bytes)? as usize;
        if draw_len > 65_536 {
            return None;
        }
        let mut draws = Vec::with_capacity(draw_len);
        for _ in 0..draw_len {
            let draw_type = match take_u8(&mut bytes)? {
                0 => DrawType::Color,
                1 => {
                    let mut matrix = [[0.0f32; 3]; 3];
                    for row in &mut matrix {
                        for v in row {
                            *v = take_f32(&mut bytes)?;
                        }
                    }
                    let gradient = take_u32(&mut bytes)? as usize;
                    if gradient >= gradients.len() {
                        return None;
                    }
                    DrawType::Gradient { matrix, gradient }
                }
                2 => {
                    let mut matrix = [[0.0f32; 3]; 3];
                    for row in &mut matrix {
                        for v in row {
                            *v = take_f32(&mut bytes)?;
                        }
                    }
                    let bitmap_id = take_u16(&mut bytes)?;
                    let is_smoothed = take_u8(&mut bytes)? != 0;
                    let is_repeating = take_u8(&mut bytes)? != 0;
                    DrawType::Bitmap(Bitmap {
                        matrix,
                        bitmap_id,
                        is_smoothed,
                        is_repeating,
                    })
                }
                _ => return None,
            };
            let mask_index_count = take_u32(&mut bytes)?;
            let v_len = take_u32(&mut bytes)? as usize;
            if v_len > 2_000_000 {
                return None;
            }
            let mut vertices = Vec::with_capacity(v_len);
            for _ in 0..v_len {
                let x = take_f32(&mut bytes)?;
                let y = take_f32(&mut bytes)?;
                let r = take_u8(&mut bytes)?;
                let g = take_u8(&mut bytes)?;
                let b = take_u8(&mut bytes)?;
                let a = take_u8(&mut bytes)?;
                vertices.push(Vertex {
                    x,
                    y,
                    color: swf::Color { r, g, b, a },
                });
            }
            let i_len = take_u32(&mut bytes)? as usize;
            if i_len > 4_000_000 {
                return None;
            }
            let mut indices = Vec::with_capacity(i_len);
            for _ in 0..i_len {
                indices.push(take_u32(&mut bytes)?);
            }
            draws.push(Draw {
                draw_type,
                vertices,
                indices,
                mask_index_count,
            });
        }
        Some(Self { draws, gradients })
    }
}
