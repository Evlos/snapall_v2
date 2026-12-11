//! Screen and window capture paths.

pub mod screen;
pub mod wgc;
pub mod window;

use crate::image::BgraImage;

/// A captured image plus the position it was taken from, in virtual-screen
/// device pixels.
#[derive(Clone, Debug)]
pub struct CapturedScreen {
    pub image: BgraImage,
    /// Left edge of the capture in virtual-screen device pixels.
    pub origin_x: i32,
    /// Top edge of the capture in virtual-screen device pixels.
    pub origin_y: i32,
}
