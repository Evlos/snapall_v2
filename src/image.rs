//! Shared image type used across capture, marking and saving.
//!
//! Buffers are 8-bit BGRA, top-down (row 0 is the top of the image). This is the
//! layout produced by GDI `BitBlt` into a 32-bpp DIB and by Windows Graphics Capture
//! when requesting `ColorFormat::Bgra8`.

use anyhow::{bail, Result};

#[derive(Clone, Debug)]
pub struct BgraImage {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, top-down BGRA.
    pub data: Vec<u8>,
}

impl BgraImage {
    pub fn new(width: u32, height: u32) -> Self {
        let len = width as usize * height as usize * 4;
        Self {
            width,
            height,
            data: vec![0; len],
        }
    }

    pub fn from_bgra(width: u32, height: u32, data: Vec<u8>) -> Result<Self> {
        let expected = width as usize * height as usize * 4;
        if data.len() != expected {
            bail!("expected {} bytes for {}x{} image, got {}", expected, width, height, data.len());
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// The pixel at `(x, y)`, in BGRA.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = ((y as usize) * self.width as usize + x as usize) * 4;
        [
            self.data[index],
            self.data[index + 1],
            self.data[index + 2],
            self.data[index + 3],
        ]
    }

    /// Sets the pixel at `(x, y)`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_pixel(&mut self, x: u32, y: u32, bgra: [u8; 4]) {
        let i = ((y as usize) * self.width as usize + x as usize) * 4;
        self.data[i..i + 4].copy_from_slice(&bgra);
    }

    /// Whether every pixel of the picture has the same colour.
    ///
    /// Such a picture carries no information: a window that cannot draw
    /// itself fills the bitmap with one colour, and the compositor hands
    /// out a blank surface for a window that has not presented anything yet.
    /// The alpha channel is left out of the comparison, because it is not
    /// reliable in every capture path.
    pub fn is_flat(&self) -> bool {
        let mut pixels = self.data.chunks_exact(4);
        let Some(first) = pixels.next() else {
            return true;
        };
        pixels.all(|px| px[0] == first[0] && px[1] == first[1] && px[2] == first[2])
    }

    /// Whether every pixel of the picture is black.
    ///
    /// `PrintWindow` reports success while drawing nothing at all, so this is
    /// how a window that cannot render itself is recognised.
    pub fn is_all_black(&self) -> bool {
        self.is_flat() && self.data[0] == 0 && self.data[1] == 0 && self.data[2] == 0
    }

    /// Makes every pixel opaque.
    ///
    /// The compositor hands out its frames with an alpha channel that says
    /// nothing, and a picture with a transparent pixel would show up as a
    /// hole in the thumbnail and in the clipboard.
    pub fn set_opaque_alpha(&mut self) {
        for px in self.data.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    /// Crop a sub-rectangle. The rectangle is clipped to the image bounds.
    pub fn crop(&self, x: i32, y: i32, width: u32, height: u32) -> Option<BgraImage> {
        let x0 = x.max(0) as u32;
        let y0 = y.max(0) as u32;
        let x1 = (x.max(0) as u64 + width as u64).min(self.width as u64) as u32;
        let y1 = (y.max(0) as u64 + height as u64).min(self.height as u64) as u32;
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let w = x1 - x0;
        let h = y1 - y0;
        let mut out = BgraImage::new(w, h);
        for row in 0..h {
            let src_start = ((y0 + row) as usize * self.width as usize + x0 as usize) * 4;
            let dst_start = (row as usize) * w as usize * 4;
            out.data[dst_start..dst_start + w as usize * 4]
                .copy_from_slice(&self.data[src_start..src_start + w as usize * 4]);
        }
        Some(out)
    }

    /// Convert to tightly packed RGBA (the layout the `image` crate expects).
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = self.data.clone();
        for px in out.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        out
    }

    pub fn to_image(&self) -> Result<image::RgbaImage> {
        image::RgbaImage::from_raw(self.width, self.height, self.to_rgba())
            .ok_or_else(|| anyhow::anyhow!("failed to build image"))
    }

    /// Encode as JPEG at the given quality (1-100).
    pub fn encode_jpeg(&self, quality: u8) -> Result<Vec<u8>> {
        let rgba = self.to_image()?;
        let mut buf = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
        encoder
            .encode_image(&rgba)
            .map_err(|e| anyhow::anyhow!("failed to encode jpeg: {e}"))?;
        Ok(buf)
    }
}
