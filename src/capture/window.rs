//! Active-window capture via `PrintWindow`.

use crate::capture::screen::virtual_screen_rect;
use crate::capture::{to_hwnd, CapturedScreen, DibSurface};
use crate::win::window::window_bounds;
use anyhow::{bail, Context, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{BitBlt, GetDC, ReleaseDC, CAPTUREBLT, SRCCOPY};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};

/// `PW_RENDERFULLCONTENT` is not exported by the `windows` crate, so define it
/// here. It asks the window to render its full content, including parts that
/// are not visible on screen.
const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

/// Captures the window identified by the raw `HWND` value.
///
/// Falls back to cropping the on-screen pixels when `PrintWindow` yields an
/// empty (all-black) frame, which is what happens for most DirectX and
/// self-drawn windows.
pub fn capture_window(hwnd: isize) -> Result<CapturedScreen> {
    let handle = to_hwnd(hwnd);

    // The visible frame of the window, without the invisible resize border
    // that `GetWindowRect` reports.
    let rect = window_bounds(handle).context("the window has no usable rectangle")?;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        bail!("window has an empty rectangle (minimised or zero-sized)");
    }

    // ---- primary path: let the window draw itself into our DC ----
    {
        let surface = DibSurface::new(width, height)?;
        let printed = unsafe { PrintWindow(handle, surface.dc(), PW_RENDERFULLCONTENT) }.as_bool()
            || unsafe { PrintWindow(handle, surface.dc(), PRINT_WINDOW_FLAGS(0)) }.as_bool();

        if printed && !surface.is_all_black() {
            return Ok(CapturedScreen {
                image: surface.to_image(),
                origin_x: rect.left,
                origin_y: rect.top,
            });
        }
    }

    // ---- second path: ask the compositor for the window's own image ----
    // PrintWindow renders the window itself, which does not work for DirectX
    // and other GPU rendered windows: they return a black frame. The Windows
    // Graphics Capture asks the compositor instead.
    if crate::capture::wgc::is_supported() {
        match crate::capture::wgc::capture_window(hwnd) {
            Ok(image) => {
                return Ok(CapturedScreen {
                    image,
                    origin_x: rect.left,
                    origin_y: rect.top,
                });
            }
            Err(error) => {
                eprintln!(
                    "[snapall] warning: the graphics capture did not work: {error}"
                );
            }
        }
    }

    // ---- fallback: crop the window's visible pixels off the screen ----
    let (screen_left, screen_top, screen_width, screen_height) = virtual_screen_rect();
    let visible = intersect(
        rect,
        RECT {
            left: screen_left,
            top: screen_top,
            right: screen_left + screen_width,
            bottom: screen_top + screen_height,
        },
    );
    let Some(visible) = visible else {
        bail!("window is not visible on any screen");
    };

    let visible_width = visible.right - visible.left;
    let visible_height = visible.bottom - visible.top;

    // The image keeps the window's full size; the visible part is blitted at
    // its offset inside it, so the origin stays the window's top-left.
    let surface = DibSurface::new(width, height)?;
    let screen = unsafe { GetDC(None) };
    if screen.is_invalid() {
        bail!("GetDC(NULL) failed");
    }
    let dest_x = visible.left - rect.left;
    let dest_y = visible.top - rect.top;
    let copied = unsafe {
        BitBlt(
            surface.dc(),
            dest_x,
            dest_y,
            visible_width,
            visible_height,
            Some(screen),
            visible.left,
            visible.top,
            SRCCOPY | CAPTUREBLT,
        )
    }
    .is_ok()
        || unsafe {
            BitBlt(
                surface.dc(),
                dest_x,
                dest_y,
                visible_width,
                visible_height,
                Some(screen),
                visible.left,
                visible.top,
                SRCCOPY,
            )
        }
        .is_ok();
    unsafe { ReleaseDC(None, screen) };

    if !copied {
        bail!("BitBlt of the window's screen pixels failed");
    }

    Ok(CapturedScreen {
        image: surface.to_image(),
        origin_x: rect.left,
        origin_y: rect.top,
    })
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
