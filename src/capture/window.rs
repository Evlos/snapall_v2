//! Active-window capture.
//!
//! The picture of a window can come from three places, and they are tried in
//! this order:
//!
//! 1. the window draws itself into our bitmap (`PrintWindow`);
//! 2. the compositor's own copy of the window (Windows Graphics Capture);
//! 3. the pixels of the screen, where the window is.
//!
//! Every path has its own idea of where the window starts, and the
//! measurements say:
//!
//! * `PrintWindow` without `PW_CLIENTONLY` draws the window with the top
//!   left corner of the *window rectangle* in the top left corner of the
//!   bitmap, so the wanted region is cut out of a picture that is as big as
//!   the whole window;
//! * `PrintWindow` with `PW_CLIENTONLY` draws the *client area* with the top
//!   left corner of the client area in the top left corner of the bitmap;
//! * the graphics capture hands out a picture of the size of the *visible
//!   frame*, with the frame in its top left corner.
//!
//! So the wanted region is cut out of the picture of every path, and the
//! region that is asked for is either the client area or the visible frame.

use crate::capture::screen::{capture_rect, virtual_screen_rect};
use crate::capture::{to_hwnd, BgraImage, CapturedScreen, DibSurface};
use crate::win::window::{client_bounds, window_bounds, window_rect};
use anyhow::{bail, Result};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};

/// `PW_RENDERFULLCONTENT` is not exported by the `windows` crate, so define it
/// here. It asks the window to render its full content, including parts that
/// are not visible on screen.
const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

/// `PW_CLIENTONLY` is not exported either: it asks the window to render only
/// its client area, without the title bar and the frame.
const PW_CLIENTONLY: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(1);

/// Captures the window identified by the raw `HWND` value.
///
/// `exclude_frame` leaves the title bar and the frame of the window out of
/// the picture: only the client area, the part the program draws into, is
/// captured.
///
/// A path is only used when it produces a picture with something in it. The
/// compositor hands out an empty surface for a window that has not presented
/// anything yet, and saving that would be a blank sheet instead of a picture
/// of the window. When no path has anything to show, the failure is
/// reported instead of a blank file.
pub fn capture_window(hwnd: isize, exclude_frame: bool) -> Result<CapturedScreen> {
    let handle = to_hwnd(hwnd);

    // The three rectangles of the window, in screen pixels.
    let frame = window_bounds(handle);
    let client = client_bounds(handle);
    let window = window_rect(handle);

    // The region the picture is supposed to show.
    let target = match exclude_frame {
        true => client.or(frame),
        false => frame.or(window),
    };
    let Some(target) = target else {
        bail!("the window has no usable rectangle");
    };
    if target.right <= target.left || target.bottom <= target.top {
        bail!("the window has an empty rectangle (minimised or zero-sized)");
    }

    // The first path that has something to show wins. The later paths are
    // only tried when the earlier one fails or produces a flat picture; the
    // compositor path takes long enough to be noticed as a hitch, and the
    // screen capture is a full-surface BitBlt.
    let mut fallback: Option<CapturedScreen> = None;
    let mut screen: Option<CapturedScreen> = None;
    let mut screen_captured = false;

    if let Some(own) = draw_own_content(handle, window, client, target, exclude_frame) {
        if has_content(&own.image, target, &mut screen, &mut screen_captured) {
            return Ok(own);
        }
        // A blank picture is kept as a last resort: the window really can be
        // one single colour, and then the screen shows the same.
        fallback = Some(own);
    }

    if let Some(compositor) = compositor_copy(hwnd, frame, target) {
        if has_content(
            &compositor.image,
            target,
            &mut screen,
            &mut screen_captured,
        ) {
            return Ok(compositor);
        }
        fallback.get_or_insert(compositor);
    }

    // The screen itself, when the window is on it.
    if !screen_captured {
        screen = screen_pixels(target);
    }
    if let Some(screen) = screen {
        return Ok(screen);
    }

    match fallback {
        Some(capture) => Ok(capture),
        None => bail!("the window could not be captured: every method returned an empty picture"),
    }
}

/// Whether a candidate picture has something to show.
///
/// A flat picture is only trusted when the screen where the window is shows
/// the same flat colour: the compositor and `PrintWindow` hand out a flat
/// surface for a window that has not drawn anything. The screen capture is
/// made lazily, only when a candidate actually turns out to be flat.
fn has_content(
    image: &BgraImage,
    target: RECT,
    screen: &mut Option<CapturedScreen>,
    screen_captured: &mut bool,
) -> bool {
    if !image.is_flat() {
        return true;
    }
    if !*screen_captured {
        *screen = screen_pixels(target);
        *screen_captured = true;
    }
    screen
        .as_ref()
        .is_some_and(|screen| screen.image.is_flat())
}

/// The window draws itself into our bitmap.
///
/// `PW_CLIENTONLY` puts the client area in the top left corner of the
/// bitmap, so the client area is the whole picture. Without that flag the
/// window rectangle is in the top left corner, so the wanted region has to
/// be cut out of a picture that is as big as the whole window.
fn draw_own_content(
    handle: HWND,
    window: Option<RECT>,
    client: Option<RECT>,
    target: RECT,
    exclude_frame: bool,
) -> Option<CapturedScreen> {
    let width = target.right - target.left;
    let height = target.bottom - target.top;

    // The client area on its own.
    if exclude_frame {
        if let Some(client) = client {
            let image = print_into(
                handle,
                client.right - client.left,
                client.bottom - client.top,
                PW_CLIENTONLY,
            )?;
            if !image.is_all_black() {
                return Some(CapturedScreen {
                    image,
                    origin_x: client.left,
                    origin_y: client.top,
                });
            }
        }
    }

    // The whole window, with the wanted region cut out of it.
    let window = window?;
    for flags in [PW_RENDERFULLCONTENT, PRINT_WINDOW_FLAGS(0)] {
        let Some(image) = print_into(
            handle,
            window.right - window.left,
            window.bottom - window.top,
            flags,
        ) else {
            continue;
        };
        let x = target.left - window.left;
        let y = target.top - window.top;
        let Some(cropped) = image.crop(x, y, width as u32, height as u32) else {
            continue;
        };
        // A crop that came out smaller than asked for means the window did
        // not fill the bitmap: the picture would be in the wrong place.
        if cropped.width != width as u32 || cropped.height != height as u32 {
            continue;
        }
        if cropped.is_all_black() {
            continue;
        }
        return Some(CapturedScreen {
            image: cropped,
            origin_x: target.left,
            origin_y: target.top,
        });
    }
    None
}

/// The compositor's copy of the window.
///
/// The graphics capture hands out the visible frame of the window, so the
/// wanted region has to be cut out of that.
fn compositor_copy(hwnd: isize, frame: Option<RECT>, target: RECT) -> Option<CapturedScreen> {
    if !crate::capture::wgc::is_supported() {
        return None;
    }
    let image = match crate::capture::wgc::capture_window(hwnd) {
        Ok(image) => image,
        Err(error) => {
            eprintln!("[snapall] warning: the graphics capture did not work: {error}");
            return None;
        }
    };
    let frame = frame?;
    let x = target.left - frame.left;
    let y = target.top - frame.top;
    let width = (target.right - target.left) as u32;
    let height = (target.bottom - target.top) as u32;
    let cropped = image.crop(x, y, width, height)?;
    if cropped.width != width || cropped.height != height {
        return None;
    }
    Some(CapturedScreen {
        image: cropped,
        origin_x: target.left,
        origin_y: target.top,
    })
}

/// The pixels of the screen where the window is.
///
/// Only the part of the window that is on a screen is captured: what is
/// outside of the desktop does not exist.
fn screen_pixels(target: RECT) -> Option<CapturedScreen> {
    let (left, top, width, height) = virtual_screen_rect();
    let screen = RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
    let visible = intersect(target, screen)?;
    match capture_rect(
        visible.left,
        visible.top,
        visible.right - visible.left,
        visible.bottom - visible.top,
    ) {
        Ok(capture) => Some(capture),
        Err(error) => {
            eprintln!("[snapall] warning: the screen could not be captured: {error}");
            None
        }
    }
}

/// Asks the window to draw itself into a bitmap of the given size.
fn print_into(handle: HWND, width: i32, height: i32, flags: PRINT_WINDOW_FLAGS) -> Option<BgraImage> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let surface = DibSurface::new(width, height).ok()?;
    if !unsafe { PrintWindow(handle, surface.dc(), flags) }.as_bool() {
        return None;
    }
    Some(surface.to_image())
}

/// The overlap of two rectangles, if any.
fn intersect(a: RECT, b: RECT) -> Option<RECT> {
    let left = a.left.max(b.left);
    let top = a.top.max(b.top);
    let right = a.right.min(b.right);
    let bottom = a.bottom.min(b.bottom);
    if right <= left || bottom <= top {
        return None;
    }
    Some(RECT {
        left,
        top,
        right,
        bottom,
    })
}
