//! Picking the window under the mouse.
//!
//! The windows are enumerated in z order, so the first window that contains
//! the mouse is the one the user sees. The point of the mouse must not be
//! asked to the window manager: `WindowFromPoint` would return the cropper
//! itself, which covers the whole screen.

use windows::core::BOOL;
use windows::Win32::Foundation::{FALSE, HWND, LPARAM, RECT, TRUE};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, IsIconic, IsWindowVisible,
};

/// The window classes of the desktop shell.
///
/// They cover the whole screen and are never a useful suggestion.
const SHELL_CLASSES: [&str; 6] = [
    "progman",
    "workerw",
    "xamlexplorerhostislandwindow",
    "shell_traywnd",
    "shell_secondarytraywnd",
    "notifyiconoverflowwindow",
];

/// A window that can be screenshotted.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    /// The raw handle of the window.
    pub hwnd: isize,
    /// The visible frame of the window, in screen pixels.
    pub rect: RECT,
    /// The title of the window.
    pub title: String,
}

/// The state of one search.
struct Search {
    /// The point of the mouse, in screen pixels.
    point: (i32, i32),
    /// The window that was found.
    found: Option<HWND>,
}

/// The window under the point, the topmost one first.
pub fn pick_window(point: (i32, i32)) -> Option<WindowInfo> {
    let window = window_under_point(point)?;
    window_info(window)
}

/// The window under the point, without asking it for its title.
///
/// The title of a window of another application is fetched with a message
/// that the other application has to answer: asking every window of the
/// desktop for its title while looking for one of them takes seconds. So the
/// scan only looks at the cheap properties, and the title is fetched once the
/// window is found.
fn window_under_point(point: (i32, i32)) -> Option<HWND> {
    let mut search = Search { point, found: None };

    // SAFETY: the search is a valid out-parameter and the callback only
    // writes through it.
    unsafe {
        let _ = EnumWindows(
            Some(collect),
            LPARAM(&mut search as *mut Search as isize),
        );
    }

    search.found
}

/// Every window that may be suggested, topmost first.
pub fn list_windows() -> Vec<WindowInfo> {
    let mut found: Vec<WindowInfo> = Vec::new();

    // SAFETY: the list is a valid out-parameter and the callback only
    // writes through it.
    unsafe {
        let _ = EnumWindows(
            Some(collect_all),
            LPARAM(&mut found as *mut Vec<WindowInfo> as isize),
        );
    }

    found
}

/// The window procedure of the enumeration that collects every window.
unsafe extern "system" fn collect_all(window: HWND, data: LPARAM) -> BOOL {
    let found = &mut *(data.0 as *mut Vec<WindowInfo>);
    if let Some(info) = window_info(window) {
        found.push(info);
    }
    TRUE
}

/// The window procedure of the enumeration.
unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> BOOL {
    let search = &mut *(data.0 as *mut Search);

    // Only the cheap properties are looked at: the title of a window of
    // another application is expensive.
    if !may_be_suggested(window) {
        return TRUE;
    }
    let Some(rect) = crate::win::window::window_bounds(window) else {
        return TRUE;
    };
    if contains(rect, search.point) {
        search.found = Some(window);
        // The windows are enumerated from the topmost one down, so the first
        // hit is the right one.
        return FALSE;
    }

    TRUE
}

/// Whether the rectangle contains the point.
pub fn contains(rect: RECT, point: (i32, i32)) -> bool {
    point.0 >= rect.left && point.0 < rect.right && point.1 >= rect.top && point.1 < rect.bottom
}

/// Whether the window may be suggested at all.
///
/// These checks are cheap: they do not send a message to another
/// application.
fn may_be_suggested(window: HWND) -> bool {
    if window.is_invalid() {
        return false;
    }

    // Our own windows are never a suggestion; asking one of them for its
    // title would even send a message to this thread.
    if crate::win::window::is_own_process(window) {
        return false;
    }

    // SAFETY: the handle comes from the window manager.
    if !unsafe { IsWindowVisible(window) }.as_bool() {
        return false;
    }
    // SAFETY: the handle comes from the window manager.
    if unsafe { IsIconic(window) }.as_bool() {
        return false;
    }

    // A window that the desktop window manager has cloaked is not on the
    // screen: a suspended UWP application for example. It must not be
    // suggested.
    if crate::win::window::is_cloaked(window) {
        return false;
    }

    !is_shell_surface(window)
}

/// The information about the window, if it may be suggested.
fn window_info(window: HWND) -> Option<WindowInfo> {
    if !may_be_suggested(window) {
        return None;
    }

    let rect = crate::win::window::window_bounds(window)?;

    Some(WindowInfo {
        hwnd: window.0 as isize,
        rect,
        title: window_title(window),
    })
}

/// Whether the window belongs to the desktop shell.
fn is_shell_surface(window: HWND) -> bool {
    let mut buffer = [0u16; 256];
    // SAFETY: the buffer is a valid out-parameter of the right size.
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    if length == 0 {
        return false;
    }

    let class = String::from_utf16_lossy(&buffer[..length as usize]).to_lowercase();
    SHELL_CLASSES.contains(&class.as_str())
}

/// The title of the window.
fn window_title(window: HWND) -> String {
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer is a valid out-parameter of the right size. The
    // window belongs to another process, so the message cannot deadlock.
    let length = unsafe { GetWindowTextW(window, &mut buffer) };
    if length == 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..length as usize])
}
