//! The effects that play after a screenshot was saved: the shutter sound and
//! the thumbnail that slides in at the bottom-right corner of the screen.
//!
//! Both run on their own thread so that they never block the UI.

use crate::image::BgraImage;
use anyhow::Result;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, ReleaseDC, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_SYNC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    PostQuitMessage, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, HWND_TOPMOST, LWA_ALPHA, MSG, SW_SHOWNOACTIVATE, WNDCLASSW, WM_CLOSE,
    WM_DESTROY, WM_PAINT, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

/// Class name of the thumbnail toast window.
const TOAST_CLASS: &str = "SnapAllV2ToastWindow";
/// The largest size of the thumbnail, in DIP.
const TOAST_MAX_WIDTH_DIP: f32 = 240.0;
const TOAST_MAX_HEIGHT_DIP: f32 = 160.0;
/// The distance between the thumbnail and the edge of the work area, in DIP.
const TOAST_MARGIN_DIP: f32 = 24.0;
/// The factor a small screenshot is blown up by at most.
const TOAST_MAX_UPSCALE: f32 = 2.0;
/// How long the thumbnail stays fully visible, in milliseconds.
const TOAST_VISIBLE_MS: u32 = 1000;
/// How long the fade out takes, in milliseconds.
const TOAST_FADE_MS: u32 = 260;
/// How often the fade is stepped, in milliseconds.
const TOAST_FADE_STEP_MS: u32 = 30;
/// Timer id used for the fade-out.
const TIMER_FADE: usize = 1;

/// The sound that is played after a screenshot.
///
/// A short click, converted to 16 bit PCM so that every Windows can play
/// it, and embedded in the executable: the app does not need an audio file
/// next to it.
const SHUTTER_SOUND: &[u8] = include_bytes!("../../resources/sound/click.wav");

/// Plays the shutter sound.
///
/// The sound is handed to `PlaySoundW` as a memory WAV, so that no audio
/// file has to be shipped.
pub fn play_shutter_sound() {
    // Play on a background thread, so that the caller is not blocked.
    std::thread::spawn(|| {
        let wav = shutter_wav();
        // SAFETY: the WAV data stays alive for the duration of the call,
        // because the sound is played synchronously.
        unsafe {
            let _ = PlaySoundW(
                PCWSTR(wav.as_ptr() as *const u16),
                None,
                SND_MEMORY | SND_SYNC,
            );
        }
    });
}

/// The WAV data of the shutter sound.
pub fn shutter_wav() -> &'static [u8] {
    SHUTTER_SOUND
}

/// Whether a thumbnail is on the screen right now.
///
/// The self test uses it to check that the thumbnail disappears again.
#[cfg_attr(not(test), allow(dead_code))]
pub fn toast_is_visible() -> bool {
    let class = wide(TOAST_CLASS);
    // SAFETY: the class name is a NUL-terminated UTF-16 buffer that outlives
    // the call.
    let window = unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(PCWSTR(class.as_ptr()), None)
    };
    window.is_ok()
}

/// Shows the saved screenshot as a thumbnail in the bottom-right corner of the
/// monitor that the capture came from, and fades it out again.
pub fn show_save_thumbnail(image: &BgraImage, screen_rect: RECT) -> Result<()> {
    let image = image.clone();

    std::thread::spawn(move || {
        if let Err(error) = run_toast(&image, screen_rect) {
            eprintln!("[snapall] warning: the thumbnail could not be shown: {error}");
        }
    });

    Ok(())
}

/// The state of the toast window.
struct Toast {
    image: BgraImage,
    /// The moment the toast was shown.
    shown_at: std::time::Instant,
}

/// The size of the thumbnail window, in device pixels.
///
/// The size is defined in DIP and scaled by the dpi of the monitor, so that
/// the thumbnail looks the same on every screen. A small screenshot is blown
/// up, but never by more than twice.
pub fn toast_size(image: &BgraImage, dpi: u32) -> (i32, i32) {
    let max_width = (TOAST_MAX_WIDTH_DIP * dpi as f32 / 96.0).round() as i32;
    let max_height = (TOAST_MAX_HEIGHT_DIP * dpi as f32 / 96.0).round() as i32;

    let width = image.width.max(1) as f32;
    let height = image.height.max(1) as f32;
    let scale = (max_width as f32 / width)
        .min(max_height as f32 / height)
        .min(TOAST_MAX_UPSCALE);

    (
        ((width * scale).round() as i32).max(1),
        ((height * scale).round() as i32).max(1),
    )
}

/// The dpi of the monitor that holds the rectangle.
fn monitor_dpi(screen_rect: RECT) -> u32 {
    // SAFETY: the rectangle is a valid out-parameter.
    unsafe {
        let monitor = windows::Win32::Graphics::Gdi::MonitorFromRect(
            &screen_rect,
            windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
        );
        if monitor.is_invalid() {
            return 96;
        }

        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let result = windows::Win32::UI::HiDpi::GetDpiForMonitor(
            monitor,
            windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
            &mut dpi_x,
            &mut dpi_y,
        );
        if result.is_ok() {
            dpi_x.max(96)
        } else {
            96
        }
    }
}

/// Shows the toast window and keeps it alive until the fade-out is done.
fn run_toast(image: &BgraImage, screen_rect: RECT) -> Result<()> {
    // SAFETY: the calls below are all made on the thread that owns the
    // window, which is this one.
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();

        let class = crate::win::class::register(
            TOAST_CLASS,
            WNDCLASSW {
                lpfnWndProc: Some(toast_window_proc),
                hInstance: instance,
                ..Default::default()
            },
        )?;

        let state = Box::new(Toast {
            image: image.clone(),
            shown_at: std::time::Instant::now(),
        });

        let title = wide("");
        let dpi = monitor_dpi(screen_rect);
        let (width, height) = toast_size(image, dpi);
        let window = CreateWindowExW(
            // The thumbnail must not swallow the clicks of the user.
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            class.name(),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )?;
        let window = HWND(window.0);

        // The state is handed to the window procedure through the window's
        // user data.
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            window,
            windows::Win32::UI::WindowsAndMessaging::GWL_USERDATA,
            Box::into_raw(state) as isize,
        );

        // Move the window to the bottom-right corner of its monitor, then show
        // it without taking the focus away from whatever the user is doing.
        position_toast(window, screen_rect, dpi);
        // The window is painted with GDI, so it needs the plain alpha mode;
        // the fade then changes the alpha of the whole window.
        let _ = SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA);
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);

        // Fade out, then close.
        SetTimer(Some(window), TIMER_FADE, TOAST_FADE_STEP_MS, None);

        // Pump the messages of this thread until the window is destroyed.
        let mut message = MSG::default();
        loop {
            let result = GetMessageW(&mut message, None, 0, 0);
            if result.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    Ok(())
}

/// Puts the toast in the bottom-right corner of the monitor that holds
/// `screen_rect`.
fn position_toast(window: HWND, screen_rect: RECT, dpi: u32) {
    // The distance to the edge of the work area is given in DIP.
    let margin = (TOAST_MARGIN_DIP * dpi as f32 / 96.0).round() as i32;

    // SAFETY: the window is valid.
    unsafe {
        let mut monitor = windows::Win32::Graphics::Gdi::MONITORINFO {
            cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32,
            ..Default::default()
        };
        // The toast belongs on the monitor the screenshot came from, not on
        // the one the toast window happens to be created on.
        let monitor_handle = windows::Win32::Graphics::Gdi::MonitorFromRect(
            &screen_rect,
            windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
        );
        if !monitor_handle.is_invalid()
            && windows::Win32::Graphics::Gdi::GetMonitorInfoW(monitor_handle, &mut monitor)
                .as_bool()
        {
            let work = monitor.rcWork;
            let mut size = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(window, &mut size);
            let left = work.right - (size.right - size.left) - margin;
            let top = work.bottom - (size.bottom - size.top) - margin;
            let _ = SetWindowPos(
                window,
                Some(HWND_TOPMOST),
                left,
                top,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
            );
            return;
        }

        // Without monitor information, fall back to the capture rectangle.
        let mut size = RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(window, &mut size);
        let left = screen_rect.right - (size.right - size.left) - margin;
        let top = screen_rect.bottom - (size.bottom - size.top) - margin;
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            left,
            top,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
        );
    }
}

/// Draws the thumbnail into the toast window.
fn draw_toast(window: HWND, image: &BgraImage) {
    // SAFETY: the window and the image are valid.
    unsafe {
        // The painting has to go through BeginPaint/EndPaint: with GetDC the
        // update region is never cleared, and the window would ask to be
        // painted again and again — the queue fills up with WM_PAINT and the
        // timer that fades the thumbnail out never gets through.
        let mut paint = PAINTSTRUCT::default();
        let window_dc = BeginPaint(window, &mut paint);

        let mut rect = RECT::default();
        let _ = GetClientRect(window, &mut rect);
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            let _ = EndPaint(window, &paint);
            return;
        }

        let memory_dc = CreateCompatibleDC(Some(window_dc));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: image.width as i32,
                // A negative height means a top-down bitmap.
                biHeight: -(image.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: image.data.len() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(
            Some(memory_dc),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        );
        let Ok(bitmap) = bitmap else {
            let _ = DeleteDC(memory_dc);
            let _ = ReleaseDC(Some(window), window_dc);
            return;
        };
        std::ptr::copy_nonoverlapping(image.data.as_ptr(), bits as *mut u8, image.data.len());

        let previous = SelectObject(memory_dc, bitmap.into());

        // Fit the image into the toast, keeping the aspect ratio.
        let scale = (width as f32 / image.width as f32).min(height as f32 / image.height as f32);
        let draw_width = (image.width as f32 * scale) as i32;
        let draw_height = (image.height as f32 * scale) as i32;
        let x = (width - draw_width) / 2;
        let y = (height - draw_height) / 2;

        let _ = SetStretchBltMode(memory_dc, HALFTONE);
        let _ = StretchBlt(
            memory_dc,
            x,
            y,
            draw_width,
            draw_height,
            Some(memory_dc),
            0,
            0,
            image.width as i32,
            image.height as i32,
            SRCCOPY,
        );

        let _ = BitBlt(
            window_dc,
            0,
            0,
            width,
            height,
            Some(memory_dc),
            0,
            0,
            SRCCOPY,
        );

        SelectObject(memory_dc, previous);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory_dc);
        let _ = EndPaint(window, &paint);
    }
}

/// The window procedure of the toast window.
unsafe extern "system" fn toast_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_PAINT => {
            let pointer = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                window,
                windows::Win32::UI::WindowsAndMessaging::GWL_USERDATA,
            );
            if pointer != 0 {
                let toast = unsafe { &*(pointer as *const Toast) };
                draw_toast(window, &toast.image);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_FADE {
                let pointer = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::GWL_USERDATA,
                );
                let elapsed = if pointer != 0 {
                    let toast = unsafe { &*(pointer as *const Toast) };
                    toast.shown_at.elapsed().as_millis() as u32
                } else {
                    TOAST_VISIBLE_MS + TOAST_FADE_MS
                };
                let total = TOAST_VISIBLE_MS + TOAST_FADE_MS;
                if elapsed >= total {
                    // The toast has been visible long enough.
                    unsafe {
                        let _ = DestroyWindow(window);
                    }
                } else if elapsed >= TOAST_VISIBLE_MS {
                    // The thumbnail stays fully visible for a second, then it
                    // fades out.
                    let alpha = (255 * (total - elapsed) / TOAST_FADE_MS) as u8;
                    unsafe {
                        let _ = SetLayeredWindowAttributes(window, COLORREF(0), alpha, LWA_ALPHA);
                        let _ = InvalidateRect(Some(window), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(window);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Converts a Rust string into a wide string with a null terminator.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
