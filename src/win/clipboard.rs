//! Clipboard access.
//!
//! SnapAll publishes images as `CF_DIB`: a `BITMAPINFOHEADER` followed by
//! bottom-up 32-bit BGRA rows with a zeroed alpha byte, which is what every
//! image editor on Windows expects.

use crate::image::BgraImage;
use anyhow::Result;

/// Copies the image to the clipboard as `CF_DIB`.
pub fn copy_bgra_to_clipboard(image: &BgraImage) -> Result<()> {
    todo!()
}
