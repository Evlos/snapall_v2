//! Annotation primitives and their rasterisation.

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

/// Rasterises the marks onto the image, in place.
pub fn draw_marks(image: &mut crate::image::BgraImage, marks: &[Mark]) {
    todo!()
}
