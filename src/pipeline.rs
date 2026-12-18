//! The shared "publish a screenshot" pipeline.
//!
//! Every place that produces a screenshot (the region cropper, the floating
//! reference window, the full-screen and active-window captures) goes through
//! this module, so that saving always does the same three things: write the
//! JPEG, copy it to the clipboard when the settings ask for it, and play the
//! save effects.

use crate::capture::CapturedScreen;
use crate::image::BgraImage;
use crate::marks::{Mark, draw_marks};
use crate::save::{save_dir_for, save_jpeg, timestamp_name};
use crate::win::clipboard::copy_bgra_to_clipboard;
use crate::win::effects::{play_shutter_sound, show_save_thumbnail};
use crate::win::registry::Settings;
use anyhow::Result;
use std::path::PathBuf;
use windows::Win32::Foundation::RECT;

/// Renders the `region` of `capture` and draws the `marks` onto it.
///
/// Both the region and the marks are in capture-local device pixels, so the
/// result is exactly the pixels the user saw on screen.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_region(
    capture: &CapturedScreen,
    region: RECT,
    marks: &[Mark],
) -> Result<BgraImage> {
    render_region_in(
        &capture.image.data,
        capture.image.width,
        capture.image.height,
        region,
        marks,
    )
}

/// Renders `region` of a raw top-down BGRA image and draws the `marks`.
///
/// The cropper keeps the full-screen pixels inside its GPUI texture, so it
/// renders the selection straight from the texture bytes instead of holding
/// a second copy of the whole screen.
pub fn render_region_in(
    bytes: &[u8],
    image_width: u32,
    image_height: u32,
    region: RECT,
    marks: &[Mark],
) -> Result<BgraImage> {
    let width = region.right - region.left;
    let height = region.bottom - region.top;
    if width <= 0 || height <= 0 {
        anyhow::bail!("the region to render is empty");
    }

    let expected = image_width as usize * image_height as usize * 4;
    if bytes.len() < expected {
        anyhow::bail!("the capture buffer is smaller than its dimensions");
    }

    let x0 = region.left.max(0) as u32;
    let y0 = region.top.max(0) as u32;
    let x1 = (region.left.max(0) as u64 + width as u64).min(image_width as u64) as u32;
    let y1 = (region.top.max(0) as u64 + height as u64).min(image_height as u64) as u32;
    if x1 <= x0 || y1 <= y0 {
        anyhow::bail!("the region to render lies outside the capture");
    }

    let clipped_width = x1 - x0;
    let clipped_height = y1 - y0;
    let mut image = BgraImage::new(clipped_width, clipped_height);
    for row in 0..clipped_height {
        let src_start = ((y0 + row) as usize * image_width as usize + x0 as usize) * 4;
        let dst_start = row as usize * clipped_width as usize * 4;
        image.data[dst_start..dst_start + clipped_width as usize * 4]
            .copy_from_slice(&bytes[src_start..src_start + clipped_width as usize * 4]);
    }

    // The marks are stored in capture coordinates; move them into the region.
    let shifted: Vec<Mark> = marks
        .iter()
        .map(|mark| Mark {
            kind: mark.kind,
            a: (
                mark.a.0 - region.left as f32,
                mark.a.1 - region.top as f32,
            ),
            b: (
                mark.b.0 - region.left as f32,
                mark.b.1 - region.top as f32,
            ),
            color: mark.color,
        })
        .collect();
    draw_marks(&mut image, &shifted);

    Ok(image)
}

/// Writes `image` as a JPEG into the save directory configured for `process_name`.
pub fn save_image(
    image: &BgraImage,
    process_name: &str,
    settings: &Settings,
) -> Result<PathBuf> {
    let dir = save_dir_for(&settings.save_root, process_name, settings.use_process_folder);
    save_jpeg(&dir, &timestamp_name(), image, settings.jpeg_quality)
}

/// Saves `image`, copies it to the clipboard when the settings ask for it, and
/// plays the shutter sound and the thumbnail toast.
///
/// The clipboard copy and the effects are best-effort: the screenshot is
/// already on disk at that point, and a failure there must not turn a
/// successful save into a reported failure.
pub fn publish_image(
    image: &BgraImage,
    process_name: &str,
    settings: &Settings,
    screen_rect: RECT,
) -> Result<PathBuf> {
    let path = save_image(image, process_name, settings)?;

    if settings.auto_copy_on_save {
        if let Err(error) = copy_bgra_to_clipboard(image) {
            eprintln!("[snapall] warning: the screenshot could not be copied to the clipboard: {error}");
        }
    }

    if settings.play_sound {
        play_shutter_sound();
    }
    if let Err(error) = show_save_thumbnail(image, screen_rect) {
        eprintln!("[snapall] warning: the thumbnail could not be shown: {error}");
    }

    // The app has no window of its own, so the balloon is the confirmation
    // that the screenshot was written.
    crate::win::agent::notify(&format!("已保存到 {}", path.display()));

    Ok(path)
}
