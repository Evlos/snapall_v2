//! Whole-desktop capture via GDI.

use crate::capture::CapturedScreen;
use anyhow::Result;

/// The bounding rectangle of the virtual desktop, in device pixels
/// `(left, top, width, height)`.
pub fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    todo!()
}

/// Captures every pixel of the virtual desktop.
pub fn capture_virtual_screen() -> Result<CapturedScreen> {
    todo!()
}
