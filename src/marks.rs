//! Annotation primitives and their rasterisation.

use crate::image::BgraImage;
use tiny_skia::{
    Color, IntSize, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Shader, Stroke, Transform,
};

/// Pen width used by the original GDI drawing code.
pub const PEN_WIDTH: f32 = 3.0;

/// The kind of annotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    Arrow,
    Rect,
}

/// A single annotation, in device pixels of the capture it belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub kind: MarkKind,
    /// Start point (arrow tail, rectangle top-left).
    pub a: (f32, f32),
    /// End point (arrow head, rectangle bottom-right).
    pub b: (f32, f32),
    /// Colour as a Win32 `COLORREF` (0x00BBGGRR).
    pub color: u32,
}

/// A straight line of a mark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkSegment {
    /// The start of the line, in device pixels.
    pub from: (f32, f32),
    /// The end of the line, in device pixels.
    pub to: (f32, f32),
}

/// The geometry of a mark: the lines that have to be drawn.
///
/// The preview on the screen and the saved image both use this, so that the
/// two cannot drift apart. The geometry follows the original `DrawMark` and
/// `DrawArrow`: a rectangle is stroked as an outline, an arrow is a shaft
/// from `a` to `b` plus two barbs at `b`.
pub fn mark_segments(mark: Mark) -> Vec<MarkSegment> {
    let (ax, ay) = (mark.a.0, mark.a.1);
    let (bx, by) = (mark.b.0, mark.b.1);
    if !ax.is_finite() || !ay.is_finite() || !bx.is_finite() || !by.is_finite() {
        return Vec::new();
    }

    match mark.kind {
        MarkKind::Rect => {
            let left = ax.min(bx);
            let top = ay.min(by);
            let right = ax.max(bx);
            let bottom = ay.max(by);
            if right - left < 1.0 || bottom - top < 1.0 {
                return Vec::new();
            }
            // GDI device coordinates address pixel corners, and tiny-skia uses
            // the same convention, so the mark coordinates are used as they
            // are. GDI's `Rectangle` treats the right and bottom edges as
            // exclusive, hence the `-1` there.
            vec![
                MarkSegment {
                    from: (left, top),
                    to: (right - 1.0, top),
                },
                MarkSegment {
                    from: (right - 1.0, top),
                    to: (right - 1.0, bottom - 1.0),
                },
                MarkSegment {
                    from: (right - 1.0, bottom - 1.0),
                    to: (left, bottom - 1.0),
                },
                MarkSegment {
                    from: (left, bottom - 1.0),
                    to: (left, top),
                },
            ]
        }
        MarkKind::Arrow => {
            let mut segments = vec![MarkSegment {
                from: (ax, ay),
                to: (bx, by),
            }];

            let dx = bx - ax;
            let dy = by - ay;
            let len = (dx * dx + dy * dy).sqrt();
            if len > 3.0 {
                let (ux, uy) = (dx / len, dy / len);
                let head_len = 16.0f32.min(7.0f32.max(len * 0.30));
                const ANGLE: f32 = 0.45;
                for sign in [1.0f32, -1.0] {
                    let (rx, ry) = rotate(ux, uy, ANGLE * sign);
                    // The original truncates the barb end point to whole pixels.
                    let ex = (bx - head_len * rx).trunc();
                    let ey = (by - head_len * ry).trunc();
                    segments.push(MarkSegment {
                        from: (bx, by),
                        to: (ex, ey),
                    });
                }
            }
            segments
        }
    }
}

/// Rasterises the marks onto the image, in place.
///
/// The geometry follows the original `DrawMark`/`DrawArrow`: a rectangle is
/// stroked as an outline, an arrow is a shaft from `a` to `b` plus two barbs
/// at `b`.
pub fn draw_marks(image: &mut BgraImage, marks: &[Mark]) {
    if image.is_empty() || marks.is_empty() {
        return;
    }

    let Some(size) = IntSize::from_wh(image.width, image.height) else {
        return;
    };

    // The capture is opaque, so straight alpha and premultiplied alpha coincide
    // and the BGRA -> RGBA conversion is a plain channel swap.
    let mut rgba = Vec::with_capacity(image.data.len());
    for px in image.data.chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 0xFF]);
    }

    let Some(mut pixmap) = Pixmap::from_vec(rgba, size) else {
        return;
    };

    for mark in marks {
        let Some(path) = build_path(*mark) else {
            continue;
        };
        let paint = Paint {
            shader: Shader::SolidColor(colorref_to_color(mark.color)),
            ..Paint::default()
        };
        let stroke = Stroke {
            width: PEN_WIDTH,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            miter_limit: 4.0,
            dash: None,
        };

        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    // Back to BGRA; the image stays fully opaque.
    let mut data = Vec::with_capacity(pixmap.data().len());
    for px in pixmap.data().chunks_exact(4) {
        data.extend_from_slice(&[px[2], px[1], px[0], 0xFF]);
    }
    image.data = data;
}

/// Builds the stroked outline of a mark.
fn build_path(mark: Mark) -> Option<tiny_skia::Path> {
    let segments = mark_segments(mark);
    if segments.is_empty() {
        return None;
    }

    let mut builder = PathBuilder::new();
    for segment in segments {
        builder.move_to(segment.from.0, segment.from.1);
        builder.line_to(segment.to.0, segment.to.1);
    }
    builder.finish()
}

/// Rotates a vector by `angle` radians (counter-clockwise).
fn rotate(vx: f32, vy: f32, angle: f32) -> (f32, f32) {
    let (s, c) = angle.sin_cos();
    (vx * c - vy * s, vx * s + vy * c)
}

/// Converts a Win32 `COLORREF` (0x00BBGGRR) to an opaque tiny-skia colour.
fn colorref_to_color(colorref: u32) -> Color {
    let r = (colorref & 0xFF) as u8;
    let g = ((colorref >> 8) & 0xFF) as u8;
    let b = ((colorref >> 16) & 0xFF) as u8;
    Color::from_rgba8(r, g, b, 0xFF)
}

