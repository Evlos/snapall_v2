//! Window capture via Windows Graphics Capture.
//!
//! WGC asks the compositor for the window's own swap chain, so it works for
//! DirectX and other GPU-rendered windows where `PrintWindow` returns black,
//! and it does not stall the game's rendering the way a GDI blit does.

use crate::image::BgraImage;
use anyhow::Result;

/// Whether Windows Graphics Capture is usable on this system.
pub fn is_supported() -> bool {
    todo!()
}

/// Captures a single frame of the window identified by the raw `HWND` value.
pub fn capture_window(hwnd: isize) -> Result<BgraImage> {
    todo!()
}
