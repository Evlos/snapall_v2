//! Screen and window capture paths.

// The application shell drives this module; the items are public API of the
// capture layer and are only unused while that wiring is still landing.
#![allow(dead_code)]

pub mod screen;
pub mod wgc;
pub mod window;

use crate::image::BgraImage;
use anyhow::{bail, Context, Result};
use std::ffi::c_void;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HDC, HBITMAP, HGDIOBJ, BI_RGB,
};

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

/// A 32-bpp top-down BGRA DIB selected into a memory device context.
///
/// The pixel buffer is owned by GDI, so it stays valid until the surface is
/// dropped; [`DibSurface::to_image`] copies it out.
pub(crate) struct DibSurface {
    dc: HDC,
    dib: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl DibSurface {
    /// Creates a `width` x `height` 32-bpp BI_RGB DIB. A negative `biHeight`
    /// makes the rows top-down, which is the layout `BgraImage` expects.
    pub(crate) fn new(width: i32, height: i32) -> Result<Self> {
        if width <= 0 || height <= 0 {
            bail!("invalid DIB size {width}x{height}");
        }

        let screen = unsafe { GetDC(None) };
        if screen.is_invalid() {
            bail!("GetDC(NULL) failed");
        }

        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        info.bmiHeader.biSizeImage = (width as u32) * (height as u32) * 4;

        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = match unsafe {
            CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        } {
            Ok(dib) => dib,
            Err(e) => {
                unsafe { ReleaseDC(None, screen) };
                return Err(anyhow::Error::new(e)).context("CreateDIBSection failed");
            }
        };
        unsafe { ReleaseDC(None, screen) };

        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            let _ = unsafe { DeleteObject(dib.into()) };
            bail!("CreateCompatibleDC failed");
        }

        let previous = unsafe { SelectObject(dc, dib.into()) };
        if previous.is_invalid() {
            unsafe {
                let _ = DeleteDC(dc);
                let _ = DeleteObject(dib.into());
            }
            bail!("SelectObject failed");
        }

        // GDI leaves the DIB contents undefined; zero it so that regions we
        // never blit into are black instead of random memory.
        if !bits.is_null() {
            let len = (width as usize) * (height as usize) * 4;
            // SAFETY: the DIB owns `width * height * 4` bytes.
            unsafe { std::ptr::write_bytes(bits.cast::<u8>(), 0, len) };
        }

        Ok(Self {
            dc,
            dib,
            previous,
            bits: bits.cast(),
            width,
            height,
        })
    }

    pub(crate) fn dc(&self) -> HDC {
        self.dc
    }

    pub(crate) fn width(&self) -> i32 {
        self.width
    }

    pub(crate) fn height(&self) -> i32 {
        self.height
    }

    /// Whether every colour channel of every pixel is zero.
    ///
    /// `PrintWindow` reports success while filling the DC with black for
    /// windows it cannot render, so this is how a useless frame is detected.
    pub(crate) fn is_all_black(&self) -> bool {
        let len = (self.width as usize) * (self.height as usize) * 4;
        // SAFETY: the DIB owns `width * height * 4` bytes and stays alive for
        // the lifetime of the surface.
        let pixels = unsafe { std::slice::from_raw_parts(self.bits, len) };
        pixels
            .chunks_exact(4)
            .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0)
    }

    /// Copies the DIB into a top-down BGRA image with an opaque alpha channel.
    pub(crate) fn to_image(&self) -> BgraImage {
        let len = (self.width as usize) * (self.height as usize) * 4;
        // SAFETY: the DIB owns `width * height * 4` bytes and stays alive for
        // the lifetime of the surface.
        let pixels = unsafe { std::slice::from_raw_parts(self.bits, len) };
        let mut data = pixels.to_vec();
        for px in data.chunks_exact_mut(4) {
            px[3] = 0xFF;
        }
        BgraImage {
            width: self.width as u32,
            height: self.height as u32,
            data,
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.dib.into());
        }
    }
}

/// Wraps a raw `HWND` value into the type the Win32 bindings expect.
pub(crate) fn to_hwnd(raw: isize) -> HWND {
    HWND(raw as *mut c_void)
}
