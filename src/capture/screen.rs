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
    capture_rect(left, top, width, height)
}

/// Captures a rectangle of the virtual desktop.
pub fn capture_rect(left: i32, top: i32, width: i32, height: i32) -> Result<CapturedScreen> {
    if width <= 0 || height <= 0 {
        bail!("the area to capture has no size ({width}x{height})");
    }

    let surface = DibSurface::new_unzeroed(width, height)?;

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

/// The area of the virtual screen whose monitors have the same scale factor
/// as the primary monitor.
///
/// A window that spans monitors with different scale factors cannot show
/// the screen pixel by pixel: the content is scaled by the scale factor of
/// the window. The region capture therefore stays inside the area of the
/// primary scale factor, so that the pixels the user selects are the pixels
/// that are saved.
pub fn uniform_scale_rect() -> RECT {
    {
        let mut monitors = MONITORS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        monitors.clear();
    }

    let mut accumulator = RECT::default();
    // SAFETY: the callback only writes through the pointer we hand it.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor_with_dpi),
            LPARAM(&mut accumulator as *mut RECT as isize),
        );
    }

    // The monitors were collected into the shared list of this module.
    let monitors = MONITORS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if monitors.is_empty() {
        let (left, top, width, height) = virtual_screen_rect();
        return RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        };
    }

    // The primary monitor is the one at the origin of the virtual screen.
    let primary = monitors
        .iter()
        .find(|(rect, _)| rect.left <= 0 && rect.top <= 0)
        .or_else(|| monitors.first())
        .map(|(_, dpi)| *dpi)
        .unwrap_or(96);

    let mut area: Option<RECT> = None;
    for (rect, dpi) in monitors.iter() {
        if *dpi != primary {
            continue;
        }
        area = Some(match area {
            None => *rect,
            Some(current) => RECT {
                left: current.left.min(rect.left),
                top: current.top.min(rect.top),
                right: current.right.max(rect.right),
                bottom: current.bottom.max(rect.bottom),
            },
        });
    }

    match area {
        Some(area) => area,
        None => {
            let (left, top, width, height) = virtual_screen_rect();
            RECT {
                left,
                top,
                right: left + width,
                bottom: top + height,
            }
        }
    }
}

/// The monitors of the virtual screen, with their scale factor.
static MONITORS: std::sync::Mutex<Vec<(RECT, u32)>> = std::sync::Mutex::new(Vec::new());

/// Collects a monitor and its scale factor.
unsafe extern "system" fn collect_monitor_with_dpi(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    _data: LPARAM,
) -> BOOL {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return TRUE;
    }

    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    let _ = unsafe {
        windows::Win32::UI::HiDpi::GetDpiForMonitor(
            monitor,
            windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
            &mut dpi_x,
            &mut dpi_y,
        )
    };

    let mut monitors = MONITORS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    monitors.push((info.rcMonitor, dpi_x.max(96)));
    TRUE
}
