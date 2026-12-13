//! The window of the self test of the active window capture.
//!
//! It is a plain window that paints a known colour, so that the capture can
//! be checked against it: the size has to match and the pixels have to be the
//! colour the window painted.

use std::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, RedrawWindow, UpdateWindow,
    PAINTSTRUCT, RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, WNDCLASSW, WS_CAPTION,
    WS_OVERLAPPED, WS_POPUP, WS_VISIBLE,
};

/// The class name of the test window.
const WINDOW_CLASS: &str = "SnapAllV2SelfTestWindow";
/// The size of the test window.
const WIDTH: i32 = 420;
const HEIGHT: i32 = 260;
/// The colour of the test window: RGB(32, 96, 168).
const COLOR: COLORREF = COLORREF(0x00A8_6020);

/// Creates the test window and returns its handle and its size.
pub fn create_test_window() -> Option<(isize, i32, i32)> {
    // SAFETY: the window is created and used on this thread only.
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let class = crate::win::class::register(
            WINDOW_CLASS,
            WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                ..Default::default()
            },
        )
        .ok()?;

        let window = CreateWindowExW(
            Default::default(),
            class.name(),
            PCWSTR::null(),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            WIDTH,
            HEIGHT,
            None,
            None,
            Some(instance),
            None,
        )
        .ok()?;

        // The window has to be painted before it is captured.
        let _ = RedrawWindow(Some(window), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
        let _ = UpdateWindow(window);

        Some((window.0 as isize, WIDTH, HEIGHT))
    }
}

/// Creates a test window with a title bar, like every normal window.
///
/// The client area of it is smaller than the window, which is what the
/// capture without the title bar and the frame shows.
pub fn create_test_window_with_caption() -> Option<(isize, i32, i32)> {
    // SAFETY: the window is created and used on this thread only.
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let class = crate::win::class::register(
            "SnapAllV2SelfTestCaptionWindow",
            WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                ..Default::default()
            },
        )
        .ok()?;

        let window = CreateWindowExW(
            Default::default(),
            class.name(),
            PCWSTR::null(),
            WS_OVERLAPPED | WS_CAPTION | WS_VISIBLE,
            0,
            0,
            WIDTH,
            HEIGHT,
            None,
            None,
            Some(instance),
            None,
        )
        .ok()?;

        let _ = RedrawWindow(Some(window), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
        let _ = UpdateWindow(window);

        Some((window.0 as isize, WIDTH, HEIGHT))
    }
}

/// Destroys the test window.
pub fn destroy_test_window(hwnd: isize) {
    // SAFETY: the window was created by this function.
    unsafe {
        let _ = DestroyWindow(HWND(hwnd as *mut c_void));
    }
}

/// The window procedure of the test window.
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        windows::Win32::UI::WindowsAndMessaging::WM_PAINT => {
            // SAFETY: the structures are valid out-parameters.
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);

                let mut client = RECT::default();
                let _ = GetClientRect(window, &mut client);
                let brush = CreateSolidBrush(COLOR);
                FillRect(dc, &client, brush);
                let _ = DeleteObject(brush.into());

                let _ = EndPaint(window, &paint);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
