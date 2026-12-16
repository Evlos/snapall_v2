//! Choosing the window that a screenshot is taken of.
//!
//! The rules are the ones of the app:
//!
//! * the window of the foreground application is taken, but never one of our
//!   own windows — a global hotkey can fire while one of them is in front;
//! * windows that cannot be shown (invisible, minimised, hidden by the desktop
//!   window manager) are skipped;
//! * the screenshot uses the visible frame of the window, without the
//!   invisible resize border that `GetWindowRect` reports.

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible,
};

/// The last foreground window that belonged to another process.
///
/// The agent thread samples the foreground window every 400 ms, so that a
/// capture still has a window to take when the hotkey fired while one of our
/// own windows was in front.
static LAST_EXTERNAL_FOREGROUND: AtomicIsize = AtomicIsize::new(0);

/// The process that owns the window.
fn process_id(hwnd: HWND) -> Option<u32> {
    let mut process_id: u32 = 0;
    // SAFETY: the handle comes from the window manager.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
    if process_id == 0 {
        None
    } else {
        Some(process_id)
    }
}

/// The handle of a window, from its raw value.
pub fn to_handle(hwnd: isize) -> HWND {
    HWND(hwnd as *mut c_void)
}

/// Whether the window belongs to this process.
pub fn is_own_process(hwnd: HWND) -> bool {
    match process_id(hwnd) {
        // SAFETY: reading the process id of this process has no
        // preconditions.
        Some(process_id) => process_id == unsafe { GetCurrentProcessId() },
        None => false,
    }
}

/// Whether the window is hidden by the desktop window manager.
///
/// A window that is cloaked is not on the screen: it is a suspended UWP
/// application or a window that the shell has hidden. It must not be
/// suggested.
pub fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: the buffer is a valid out-parameter of the right size.
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    result.is_ok() && cloaked != 0
}

/// The frame of the window, without the invisible resize border.
///
/// `GetWindowRect` reports a border that the user cannot see; a screenshot
/// of it has a black frame around the window.
pub fn window_bounds(hwnd: HWND) -> Option<RECT> {
    let mut bounds = RECT::default();
    // SAFETY: the buffer is a valid out-parameter of the right size.
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut bounds as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if result.is_ok() && bounds.right > bounds.left && bounds.bottom > bounds.top {
        return Some(bounds);
    }

    let mut rect = RECT::default();
    // SAFETY: the rectangle is a valid out-parameter.
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        return Some(rect);
    }
    None
}

/// The whole window, including the invisible resize border.
///
/// `PrintWindow` draws the window with the origin of this rectangle in the
/// top left corner of the bitmap, so the picture has to be cut out of it
/// afterwards.
pub fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: the rectangle is a valid out-parameter.
    if !unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        return None;
    }
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    Some(rect)
}

/// The client area of the window, in screen pixels.
///
/// The client area is the part of the window without the title bar and the
/// frame: it is what the program itself draws into.
pub fn client_bounds(hwnd: HWND) -> Option<RECT> {
    let mut client = RECT::default();
    // SAFETY: the rectangle is a valid out-parameter.
    if !unsafe { GetClientRect(hwnd, &mut client) }.is_ok() {
        return None;
    }

    // The client area starts at its own origin, which has to be turned into
    // screen coordinates.
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: the point is a valid out-parameter.
    if !unsafe { ClientToScreen(hwnd, &mut origin) }.as_bool() {
        return None;
    }

    let width = client.right - client.left;
    let height = client.bottom - client.top;
    Some(RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + width,
        bottom: origin.y + height,
    })
}

/// Whether the window can be screenshotted.
pub fn is_capturable(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    if is_own_process(hwnd) {
        return false;
    }
    // SAFETY: the handle comes from the window manager.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return false;
    }
    // SAFETY: the handle comes from the window manager.
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return false;
    }
    if is_cloaked(hwnd) {
        return false;
    }
    window_bounds(hwnd).is_some()
}

/// Remembers the foreground window, when it belongs to another process.
///
/// The agent thread calls this every 400 ms.
pub fn sample_foreground_window() {
    // SAFETY: querying the foreground window has no preconditions.
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() || is_own_process(window) {
        return;
    }
    LAST_EXTERNAL_FOREGROUND.store(window.0 as isize, Ordering::SeqCst);
}

/// The window that an active-window capture takes.
///
/// The foreground window is preferred; when it is one of our own windows (a
/// global hotkey can fire while the settings dialog is open) the last window
/// of another process is used instead.
pub fn resolve_active_window() -> Option<isize> {
    // SAFETY: querying the foreground window has no preconditions.
    let foreground = unsafe { GetForegroundWindow() };
    if is_capturable(foreground) {
        return Some(foreground.0 as isize);
    }

    let last = LAST_EXTERNAL_FOREGROUND.load(Ordering::SeqCst);
    if last == 0 {
        return None;
    }
    let window = HWND(last as *mut c_void);
    if is_capturable(window) {
        Some(last)
    } else {
        None
    }
}
