//! Whole-desktop capture via GDI.

use crate::capture::{CapturedScreen, DibSurface};
use anyhow::{bail, Result};
use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    BitBlt, EnumDisplayMonitors, GetDC, GetMonitorInfoW, ReleaseDC, CAPTUREBLT, HDC, HMONITOR,
    MONITORINFO, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// The bounding rectangle of the virtual desktop, in device pixels
/// `(left, top, width, height)`.
pub fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    let mut acc = RECT::default();
    // SAFETY: the callback only writes through the pointer we hand it.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM(&mut acc as *mut RECT as isize),
        );
    }

    if acc.right > acc.left && acc.bottom > acc.top {
        return (acc.left, acc.top, acc.right - acc.left, acc.bottom - acc.top);
    }

    // No monitor enumerated: fall back to the virtual-screen metrics.
    let left = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let top = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let width = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let height = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    (left, top, width.max(0), height.max(0))
}

/// Grows the accumulated rectangle to include the monitor's bounds.
unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let acc = &mut *(data.0 as *mut RECT);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return TRUE;
    }

    let m = info.rcMonitor;
    if acc.right <= acc.left || acc.bottom <= acc.top {
        *acc = m;
    } else {
        acc.left = acc.left.min(m.left);
        acc.top = acc.top.min(m.top);
        acc.right = acc.right.max(m.right);
        acc.bottom = acc.bottom.max(m.bottom);
    }
    TRUE
}

/// Captures every pixel of the virtual desktop.
pub fn capture_virtual_screen() -> Result<CapturedScreen> {
    let (left, top, width, height) = virtual_screen_rect();
    if width <= 0 || height <= 0 {
        bail!("virtual screen has no area ({width}x{height})");
    }

    let surface = DibSurface::new(width, height)?;

    let screen = unsafe { GetDC(None) };
    if screen.is_invalid() {
        bail!("GetDC(NULL) failed");
    }
    // CAPTUREBLT includes layered windows, but it is rejected in some
    // environments, so retry without it before giving up.
    let copied = unsafe {
        BitBlt(
            surface.dc(),
            0,
            0,
            width,
            height,
            Some(screen),
            left,
            top,
            SRCCOPY | CAPTUREBLT,
        )
    }
    .is_ok()
        || unsafe {
            BitBlt(
                surface.dc(),
                0,
                0,
                width,
                height,
                Some(screen),
                left,
                top,
                SRCCOPY,
            )
        }
        .is_ok();
    unsafe { ReleaseDC(None, screen) };

    if !copied {
        bail!("BitBlt from the screen DC failed");
    }

    Ok(CapturedScreen {
        image: surface.to_image(),
        origin_x: left,
        origin_y: top,
    })
}
