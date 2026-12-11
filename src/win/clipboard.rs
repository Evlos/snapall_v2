//! Clipboard access.
//!
//! SnapAll publishes images as `CF_DIB`: a `BITMAPINFOHEADER` followed by
//! bottom-up 32-bit BGRA rows with a zeroed alpha byte, which is what every
//! image editor on Windows expects.

use crate::image::BgraImage;
use anyhow::{bail, Context, Result};
use std::time::Duration;
use windows::Win32::Foundation::{GlobalFree, HANDLE};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::CF_DIB;

/// Size of a `BITMAPINFOHEADER`.
const DIB_HEADER_SIZE: usize = 40;

/// How often the clipboard is retried while another application holds it.
const OPEN_ATTEMPTS: u32 = 12;
/// Pause between two attempts to open the clipboard.
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(15);

/// Copies the image to the clipboard as `CF_DIB`.
pub fn copy_bgra_to_clipboard(image: &BgraImage) -> Result<()> {
    if image.is_empty() {
        bail!("cannot copy an empty image to the clipboard");
    }

    let width = image.width as usize;
    let height = image.height as usize;
    let stride = width * 4;
    let pixel_bytes = stride * height;

    // A CF_DIB is a BITMAPINFOHEADER immediately followed by the pixels.
    let mut block = Vec::with_capacity(DIB_HEADER_SIZE + pixel_bytes);
    block.extend_from_slice(&40u32.to_le_bytes()); // biSize
    block.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    // A positive height means "bottom-up", which is the DIB convention; our
    // images are top-down, so the rows are flipped while copying.
    block.extend_from_slice(&(height as i32).to_le_bytes()); // biHeight
    block.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    block.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    block.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    block.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // biSizeImage
    block.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    block.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    block.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    block.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    let mut row = Vec::with_capacity(stride);
    for y in 0..height {
        let source = &image.data[(height - 1 - y) * stride..(height - y) * stride];
        row.clear();
        for pixel in source.chunks_exact(4) {
            row.push(pixel[0]); // B
            row.push(pixel[1]); // G
            row.push(pixel[2]); // R
            // CF_DIB has no alpha channel, but programs that read the fourth
            // byte as ARGB treat 255 as "fully transparent"; 0 stays opaque.
            row.push(0);
        }
        block.extend_from_slice(&row);
    }

    // SAFETY: the allocation is released below unless the clipboard takes
    // ownership of it.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, block.len()) }
        .context("could not allocate the clipboard memory")?;
    // SAFETY: `memory` is a valid movable global handle.
    let destination = unsafe { GlobalLock(memory) };
    if destination.is_null() {
        // SAFETY: the handle was never locked, so it is still ours to free.
        let _ = unsafe { GlobalFree(Some(memory)) };
        bail!("could not lock the clipboard memory");
    }
    // SAFETY: the locked block is at least `block.len()` bytes long.
    unsafe {
        std::ptr::copy_nonoverlapping(block.as_ptr(), destination.cast::<u8>(), block.len());
        let _ = GlobalUnlock(memory);
    }

    open_clipboard()?;

    let result = (|| -> Result<()> {
        // SAFETY: the clipboard is open and owned by this thread.
        unsafe { EmptyClipboard() }.context("could not empty the clipboard")?;
        // SAFETY: on success the clipboard owns the memory; on failure it is
        // still ours and gets freed below.
        unsafe { SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(memory.0))) }
            .context("could not write the image to the clipboard")?;
        Ok(())
    })();

    // SAFETY: the clipboard was opened by this thread.
    let closed = unsafe { CloseClipboard() };

    if result.is_err() {
        // SAFETY: the clipboard did not take ownership of the memory.
        let _ = unsafe { GlobalFree(Some(memory)) };
    }
    result.and_then(|()| closed.map_err(Into::into))
}

/// Opens the clipboard, retrying while another application holds it.
fn open_clipboard() -> Result<()> {
    for attempt in 0..OPEN_ATTEMPTS {
        // SAFETY: opening the clipboard without an owner window is fine.
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(());
        }
        if attempt + 1 < OPEN_ATTEMPTS {
            std::thread::sleep(OPEN_RETRY_DELAY);
        }
    }
    bail!("the clipboard is held by another application")
}
