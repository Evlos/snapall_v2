//! Saving screenshots to disk and to the clipboard.

use crate::image::BgraImage;
use anyhow::Result;
use std::path::PathBuf;

/// Writes the image as a JPEG into `dir`, using a unique file name derived
/// from `base`, and returns the path written.
pub fn save_jpeg(dir: &std::path::Path, base: &str, image: &BgraImage, quality: u8) -> Result<PathBuf> {
    todo!()
}

/// A file name derived from the current local time.
pub fn timestamp_name() -> String {
    todo!()
}
