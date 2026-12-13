//! The effects that play after a screenshot was saved: the shutter sound and
//! the thumbnail that slides in at the bottom-right corner of the screen.
//!
//! Both run on their own thread so that they never block the UI.

use crate::image::BgraImage;
use anyhow::Result;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, InvalidateRect,
    ReleaseDC, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HALFTONE, SRCCOPY,
};
use windows::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_SYNC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    PostQuitMessage, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, HWND_TOPMOST, LWA_ALPHA, MSG, SW_SHOWNOACTIVATE, WNDCLASSW, WM_CLOSE,
    WM_DESTROY, WM_PAINT, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

/// Class name of the thumbnail toast window.
const TOAST_CLASS: &str = "SnapAllV2ToastWindow";
/// Size of the thumbnail in device pixels.
const TOAST_WIDTH: i32 = 240;
const TOAST_HEIGHT: i32 = 160;
/// Distance between the toast and the edge of the monitor.
const TOAST_MARGIN: i32 = 16;
/// How long the toast is shown, in milliseconds.
const TOAST_FADE_MS: u32 = 260;
/// How often the fade is stepped, in milliseconds.
const TOAST_FADE_STEP_MS: u32 = 30;
/// Timer id used for the fade-out.
const TIMER_FADE: usize = 1;

/// Plays the shutter sound.
///
/// The sound is a short click that is synthesized here and handed to
/// `PlaySoundW` as a memory WAV, so that no audio file has to be shipped.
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

/// Builds the WAV data of the shutter sound: two clicks with a bit of noise.
fn shutter_wav() -> Vec<u8> {
    const RATE: u32 = 44_100;
    const CLICK_MS: u32 = 8;

    // Two clicks, the second one a little later.
    let clicks = [(0u32, 1.0f32), (55, 0.7)];
    let total_ms = clicks
        .iter()
        .map(|(offset, _)| offset + CLICK_MS)
        .max()
        .unwrap_or(CLICK_MS);
    let samples = (RATE * total_ms / 1000) as usize;

    let mut data = vec![0i16; samples];
    for (offset, gain) in clicks {
        let start = (RATE * offset / 1000) as usize;
        let end = start + (RATE * CLICK_MS as u32 / 1000) as usize;
        let mut seed: u32 = 0x1234_5678;
        for sample in data[start..end.min(samples)].iter_mut() {
            // A cheap deterministic noise generator, so that the click has
            // some texture without needing a random source.
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((seed >> 16) as f32 / 32_768.0) - 1.0;
            *sample = (noise * 6_000.0 * gain) as i16;
        }
    }

    let bytes = data.len() * 2;
    let mut wav = Vec::with_capacity(44 + bytes);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((36 + bytes) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(bytes as u32).to_le_bytes());
    for sample in data {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

/// Shows the saved screenshot as a thumbnail in the bottom-right corner of the
/// monitor that the capture came from, and fades it out again.
pub fn show_save_thumbnail(image: &BgraImage, screen_rect: RECT) -> Result<()> {
    let image = image.clone();
    let screen_rect = screen_rect;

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
        let window = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.name(),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            TOAST_WIDTH,
            TOAST_HEIGHT,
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
        position_toast(window, screen_rect);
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
fn position_toast(window: HWND, screen_rect: RECT) {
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
            && windows::Win32::Graphics::Gdi::GetMonitorInfoW(monitor_handle, &mut monitor).as_bool()
        {
            let work = monitor.rcWork;
            let left = work.right - TOAST_WIDTH - TOAST_MARGIN;
            let top = work.bottom - TOAST_HEIGHT - TOAST_MARGIN;
            let _ = SetWindowPos(
                window,
                Some(HWND_TOPMOST),
                left,
                top,
                TOAST_WIDTH,
                TOAST_HEIGHT,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
            );
            return;
        }

        // Without monitor information, fall back to the capture rectangle.
        let left = screen_rect.right - TOAST_WIDTH - TOAST_MARGIN;
        let top = screen_rect.bottom - TOAST_HEIGHT - TOAST_MARGIN;
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            left,
            top,
            TOAST_WIDTH,
            TOAST_HEIGHT,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
        );
    }
}

/// Draws the thumbnail into the toast window.
fn draw_toast(window: HWND, image: &BgraImage) {
    // SAFETY: the window and the image are valid.
    unsafe {
        let window_dc = GetDC(Some(window));
        let mut rect = RECT::default();
        let _ = GetClientRect(window, &mut rect);
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            let _ = ReleaseDC(Some(window), window_dc);
            return;
        }

        let memory_dc = CreateCompatibleDC(Some(window_dc));
        let mut info = BITMAPINFO {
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
            &mut info,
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
        let _ = ReleaseDC(Some(window), window_dc);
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
                    TOAST_FADE_MS
                };
                if elapsed >= TOAST_FADE_MS {
                    // The toast has been visible long enough.
                    unsafe {
                        let _ = DestroyWindow(window);
                    }
                } else {
                    let alpha = (255 * (TOAST_FADE_MS - elapsed) / TOAST_FADE_MS) as u8;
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
