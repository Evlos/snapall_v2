//! The floating reference window.
//!
//! The window is a plain top-level Win32 popup that lives on a thread of its
//! own with its own message loop, so it is completely independent of the
//! GPUI shell: it can be dragged around, zoomed with the mouse wheel, and it
//! closes itself when the user dismisses it.
//!
//! This is a port of `floatwin.cpp` of the original app.

use crate::image::BgraImage;
use anyhow::{anyhow, Result};
use std::cell::RefCell;
use std::sync::LazyLock;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DeleteDC, DeleteObject,
    EndPaint, FrameRect, GetDC, InvalidateRect, ReleaseDC, SelectObject, SetBrushOrgEx,
    SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBRUSH,
    HDC, HGDIOBJ, HALFTONE, HBITMAP, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowRect, HWND_NOTOPMOST,
    HWND_TOPMOST, LoadCursorW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetForegroundWindow, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, TrackPopupMenu,
    TranslateMessage, CS_DBLCLKS, HTCLIENT, IDC_ARROW, LWA_ALPHA, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    MSG, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WNDCLASSEXW, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
    WM_ERASEBKGND, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// Class name of the floating window.
const WINDOW_CLASS: &str = "SnapAllV2FloatingWindow";

/// Ids of the entries of the context menu.
const MENU_SAVE: usize = 100;
const MENU_COPY: usize = 101;
const MENU_TOPMOST: usize = 102;
const MENU_CLOSE: usize = 103;

/// The original app is Chinese; keep its wording.
const LABEL_SAVE: &str = "保存截图";
const LABEL_COPY: &str = "复制到剪贴板";
const LABEL_TOPMOST: &str = "始终置顶";
const LABEL_CLOSE: &str = "销毁";

/// Smallest and largest zoom factor.
const MIN_SCALE: f64 = 0.05;
const MAX_SCALE: f64 = 8.0;
/// One wheel notch zooms by this factor.
const ZOOM_STEP: f64 = 1.15;
/// The window never shrinks below this many pixels.
const MIN_SIZE: i32 = 16;

/// The colour of the one pixel border around the picture.
const BORDER_COLOR: COLORREF = COLORREF(0x0042_3C_3C);

/// The window state. It only ever lives on the thread that owns the window.
struct FloatingWindow {
    /// The picture, as a GDI bitmap.
    source: SourceBitmap,
    /// The name of the process the screenshot was taken from.
    process_name: String,
    /// The current zoom factor.
    scale: f64,
    /// Whether the window stays above all other windows.
    topmost: bool,
    /// Whether the mouse button is currently held down.
    dragging: bool,
    /// The offset of the mouse cursor inside the window, while dragging.
    drag_offset: POINT,
}

/// A 32-bpp top-down BGRA DIB selected into a memory device context.
///
/// This is the equivalent of the original app's `Bitmap32`: the picture is
/// kept in GDI memory so that it can be stretched onto the window without
/// copying it first.
struct SourceBitmap {
    dc: HDC,
    dib: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl SourceBitmap {
    /// Creates a bitmap holding a copy of `image`.
    fn new(image: &BgraImage) -> Result<Self> {
        let width = image.width as i32;
        let height = image.height as i32;
        if width <= 0 || height <= 0 {
            return Err(anyhow!("cannot show an empty image"));
        }

        // SAFETY: the handle is only used to pick a compatible device context.
        let screen = unsafe { GetDC(None) };
        if screen.is_invalid() {
            return Err(anyhow!("GetDC(NULL) failed"));
        }

        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        // A negative height makes the rows top-down, which is the layout of
        // `BgraImage`.
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        info.bmiHeader.biSizeImage = (width as u32) * (height as u32) * 4;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: the bitmap information is fully initialised.
        let dib = match unsafe {
            CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        } {
            Ok(dib) => dib,
            Err(error) => {
                unsafe { ReleaseDC(None, screen) };
                return Err(anyhow!(error).context("CreateDIBSection failed"));
            }
        };
        unsafe { ReleaseDC(None, screen) };

        // SAFETY: the device context is only used to select the bitmap into.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            unsafe {
                let _ = DeleteObject(dib.into());
            }
            return Err(anyhow!("CreateCompatibleDC failed"));
        }

        // SAFETY: the bitmap was created for this device context.
        let previous = unsafe { SelectObject(dc, dib.into()) };
        if previous.is_invalid() {
            unsafe {
                let _ = DeleteDC(dc);
                let _ = DeleteObject(dib.into());
            }
            return Err(anyhow!("SelectObject failed"));
        }

        // Copy the pixels into the DIB and make them fully opaque.
        let len = (width as usize) * (height as usize) * 4;
        if !bits.is_null() {
            // SAFETY: the DIB owns `width * height * 4` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(image.data.as_ptr(), bits.cast::<u8>(), len);
                let pixels = std::slice::from_raw_parts_mut(bits.cast::<u8>(), len);
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel[3] = 0xFF;
                }
            }
        }

        Ok(Self {
            dc,
            dib,
            previous,
            bits: bits.cast(),
            width,
            height,
        })
    }

    /// Copies the picture out of the bitmap.
    fn to_image(&self) -> BgraImage {
        let len = (self.width as usize) * (self.height as usize) * 4;
        // SAFETY: the DIB owns `width * height * 4` bytes and stays alive for
        // the lifetime of the bitmap.
        let data = unsafe { std::slice::from_raw_parts(self.bits, len) }.to_vec();
        BgraImage {
            width: self.width as u32,
            height: self.height as u32,
            data,
        }
    }
}

impl Drop for SourceBitmap {
    fn drop(&mut self) {
        // SAFETY: all handles were created by this thread and are not used
        // anywhere else.
        unsafe {
            if !self.previous.is_invalid() {
                let _ = SelectObject(self.dc, self.previous);
            }
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
            if !self.dib.is_invalid() {
                let _ = DeleteObject(self.dib.into());
            }
        }
    }
}

thread_local! {
    /// The state of the floating window of this thread.
    ///
    /// The window procedure is a plain function without captured state, so the
    /// state is kept here: window messages are always dispatched on the thread
    /// that created the window, which is the thread that owns the message
    /// loop.
    static WINDOW: RefCell<Option<Box<FloatingWindow>>> = const { RefCell::new(None) };
}

/// The atom of the registered window class.
///
/// Registering the class twice is not an error: the class is already there and
/// points at the same window procedure.
static CLASS_ATOM: LazyLock<Result<u16, String>> = LazyLock::new(|| unsafe {
    // SAFETY: querying the handle of the running module has no preconditions.
    let module = match GetModuleHandleW(PCWSTR::null()) {
        Ok(module) => module,
        Err(error) => return Err(format!("GetModuleHandleW failed: {error}")),
    };

    let class_name = wide(WINDOW_CLASS);
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        // The class must handle double clicks, otherwise saving the picture
        // with a double click never arrives.
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: HINSTANCE(module.0),
        hIcon: Default::default(),
        hCursor: match LoadCursorW(None, IDC_ARROW) {
            Ok(cursor) => cursor,
            Err(_) => Default::default(),
        },
        hbrBackground: Default::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        hIconSm: Default::default(),
    };
    let atom = RegisterClassExW(&class);
    if atom == 0 {
        let error = windows::core::Error::from_thread();
        // 1410 is ERROR_CLASS_ALREADY_EXISTS.
        if error.code().0 as u32 & 0xFFFF != 1410 {
            return Err(format!("RegisterClassExW failed: {error}"));
        }
        Ok(1)
    } else {
        Ok(atom)
    }
});

/// Runs `f` with the state of the floating window of this thread.
fn with_window<R>(f: impl FnOnce(&mut FloatingWindow) -> R) -> Option<R> {
    WINDOW.with(|slot| slot.borrow_mut().as_mut().map(|state| f(state.as_mut())))
}

/// Shows `image` in a floating, always-on-top, draggable reference window.
///
/// The window is independent of the main app: it owns its own Win32 message
/// loop on its own thread and closes itself when the user dismisses it.
/// `process_name` is the name of the process the screenshot came from and is
/// used as the window title.
pub fn show(image: BgraImage, process_name: String) {
    if image.is_empty() {
        eprintln!("[snapall] warning: the floating window was given an empty image");
        return;
    }

    let spawned = std::thread::Builder::new()
        .name("snapall-floating".to_string())
        .spawn(move || {
            if let Err(error) = run(image, process_name) {
                eprintln!("[snapall] warning: the floating window failed: {error}");
            }
        });

    if let Err(error) = spawned {
        eprintln!("[snapall] warning: the floating window thread could not be started: {error}");
    }
}

/// The body of the floating window thread.
fn run(image: BgraImage, process_name: String) -> Result<()> {
    match &*CLASS_ATOM {
        Ok(_) => {}
        Err(message) => return Err(anyhow!(message.clone())),
    }

    // SAFETY: querying the handle of the running module has no preconditions.
    let module = unsafe { GetModuleHandleW(PCWSTR::null()) }?;
    let instance = HINSTANCE(module.0);

    let source = SourceBitmap::new(&image)?;
    let (width, height) = (source.width, source.height);

    let (x, y) = initial_position(width, height);

    let class_name = wide(WINDOW_CLASS);
    let title = wide(&process_name);

    WINDOW.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(FloatingWindow {
            source,
            process_name,
            scale: 1.0,
            topmost: true,
            dragging: false,
            drag_offset: POINT::default(),
        }));
    });

    // SAFETY: the class is registered above and the instance handle is valid.
    let window = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )
    }?;

    // The window is layered so that it stays a plain popup on top of
    // everything else; a constant alpha keeps the GDI painting below fully
    // opaque.
    // SAFETY: the window was just created and is layered.
    let _ = unsafe { SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA) };

    // SAFETY: the window belongs to this thread.
    let _ = unsafe { ShowWindow(window, SW_SHOWNORMAL) };

    loop {
        let mut message = MSG::default();
        // SAFETY: the message structure is a valid out-parameter.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            // 0 means WM_QUIT, negative means an error.
            break;
        }
        // SAFETY: the message came from the queue of this thread.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    // Drop the window state (and with it the GDI bitmap) before the thread
    // ends.
    WINDOW.with(|slot| {
        slot.borrow_mut().take();
    });

    Ok(())
}

/// The position of the window when it opens: next to the mouse pointer, but
/// always inside the virtual screen.
fn initial_position(width: i32, height: i32) -> (i32, i32) {
    // SAFETY: the point is a valid out-parameter.
    let mut cursor = POINT::default();
    let _ = unsafe { GetCursorPos(&mut cursor) };

    let (left, top, screen_width, screen_height) = crate::capture::screen::virtual_screen_rect();
    let right = left + screen_width;
    let bottom = top + screen_height;

    let mut x = cursor.x - width / 2;
    let mut y = cursor.y - height / 2;
    if x < left {
        x = left;
    }
    if y < top {
        y = top;
    }
    if x + width > right {
        x = right - width;
    }
    if y + height > bottom {
        y = bottom - height;
    }

    (x, y)
}

/// The window procedure of the floating window.
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(window);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            start_dragging(window);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            drag(window);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            stop_dragging();
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            save(window);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            zoom(window, wheel_delta(wparam));
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_menu(window);
            LRESULT(0)
        }
        WM_CONTEXTMENU => {
            // The menu also opens when the right button is pressed outside
            // the client area.
            // SAFETY: the message is handled by this very procedure.
            unsafe { SendMessageW(window, WM_RBUTTONUP, Some(wparam), Some(lparam)) };
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // Stay a client area hit, the dragging is handled by ourselves.
            LRESULT(HTCLIENT as isize)
        }
        WM_CLOSE => {
            // SAFETY: the window was created by this thread.
            let _ = unsafe { DestroyWindow(window) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: posting WM_QUIT ends the message loop of this thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => {
            // SAFETY: the default window procedure handles every message we
            // do not care about.
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
    }
}

/// Draws the picture, stretched over the whole client area.
fn paint(window: HWND) {
    let mut paint = PAINTSTRUCT::default();
    // SAFETY: the window is valid and the structure is a valid out-parameter.
    let dc = unsafe { BeginPaint(window, &mut paint) };

    let mut client = RECT::default();
    // SAFETY: the window is valid and the rectangle is a valid out-parameter.
    let _ = unsafe { GetClientRect(window, &mut client) };
    let width = client.right - client.left;
    let height = client.bottom - client.top;

    let painted = with_window(|state| {
        // SAFETY: the device context comes from BeginPaint and the source
        // device context belongs to the window state.
        unsafe {
            SetStretchBltMode(dc, HALFTONE);
            let _ = SetBrushOrgEx(dc, 0, 0, None);
            let _ = StretchBlt(
                dc,
                0,
                0,
                width,
                height,
                Some(state.source.dc),
                0,
                0,
                state.source.width,
                state.source.height,
                SRCCOPY,
            );
        }
    });

    if painted.is_some() {
        // The thin frame around the picture.
        // SAFETY: the brush is created, used and deleted right here.
        unsafe {
            let border = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            let brush: HBRUSH = CreateSolidBrush(BORDER_COLOR);
            FrameRect(dc, &border, brush);
            let _ = DeleteObject(brush.into());
        }
    }

    // SAFETY: the window and the structure belong together.
    let _ = unsafe { EndPaint(window, &paint) };
}

/// Starts dragging the window with the mouse.
fn start_dragging(window: HWND) {
    // SAFETY: the window is valid.
    unsafe {
        SetCapture(window);
    }

    // SAFETY: the point and the rectangle are valid out-parameters.
    let (mut cursor, mut rect) = (POINT::default(), RECT::default());
    unsafe {
        let _ = GetCursorPos(&mut cursor);
        let _ = GetWindowRect(window, &mut rect);
    }

    with_window(|state| {
        state.dragging = true;
        state.drag_offset = POINT {
            x: cursor.x - rect.left,
            y: cursor.y - rect.top,
        };
    });
}

/// Moves the window while the mouse button is held down.
fn drag(window: HWND) {
    let offset = with_window(|state| {
        if state.dragging {
            Some(state.drag_offset)
        } else {
            None
        }
    })
    .flatten();

    let Some(offset) = offset else {
        return;
    };

    // SAFETY: the point is a valid out-parameter.
    let mut cursor = POINT::default();
    // SAFETY: the point is a valid out-parameter.
    let _ = unsafe { GetCursorPos(&mut cursor) };

    // SAFETY: the window is valid.
    let _ = unsafe {
        SetWindowPos(
            window,
            None,
            cursor.x - offset.x,
            cursor.y - offset.y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

/// Ends the drag.
fn stop_dragging() {
    with_window(|state| state.dragging = false);
    // SAFETY: releasing a capture this thread does not own is a no-op.
    let _ = unsafe { ReleaseCapture() };
}

/// The signed number of wheel notches of a `WM_MOUSEWHEEL` message.
fn wheel_delta(wparam: WPARAM) -> i16 {
    ((wparam.0 >> 16) & 0xFFFF) as u16 as i16
}

/// Zooms the picture in or out, keeping the centre of the window in place.
fn zoom(window: HWND, delta: i16) {
    let factor = if delta > 0 {
        ZOOM_STEP
    } else if delta < 0 {
        1.0 / ZOOM_STEP
    } else {
        return;
    };

    // SAFETY: the rectangle is a valid out-parameter.
    let mut rect = RECT::default();
    // SAFETY: the window is valid and the rectangle is a valid out-parameter.
    let _ = unsafe { GetWindowRect(window, &mut rect) };

    let size = with_window(|state| {
        state.scale = (state.scale * factor).clamp(MIN_SCALE, MAX_SCALE);

        let width = ((state.source.width as f64) * state.scale).round() as i32;
        let height = ((state.source.height as f64) * state.scale).round() as i32;
        (width.max(MIN_SIZE), height.max(MIN_SIZE))
    });

    let Some((width, height)) = size else {
        return;
    };

    // Keep the centre of the window where it is.
    let center_x = rect.left + (rect.right - rect.left) / 2;
    let center_y = rect.top + (rect.bottom - rect.top) / 2;

    // SAFETY: the window is valid.
    let _ = unsafe {
        SetWindowPos(
            window,
            None,
            center_x - width / 2,
            center_y - height / 2,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };

    // SAFETY: the window is valid.
    let _ = unsafe { InvalidateRect(Some(window), None, false) };
}

/// Shows the context menu and runs the entry the user picked.
fn show_menu(window: HWND) {
    // SAFETY: creating a popup menu has no preconditions.
    let menu = match unsafe { CreatePopupMenu() } {
        Ok(menu) => menu,
        Err(error) => {
            eprintln!("[snapall] warning: the floating menu could not be created: {error}");
            return;
        }
    };

    let topmost = with_window(|state| state.topmost).unwrap_or(true);

    let save_label = wide(LABEL_SAVE);
    let copy_label = wide(LABEL_COPY);
    let top_label = wide(LABEL_TOPMOST);
    let close_label = wide(LABEL_CLOSE);

    // SAFETY: the menu handle is valid and the labels are NUL-terminated
    // UTF-16 buffers that outlive the calls.
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING, MENU_SAVE, PCWSTR(save_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_COPY, PCWSTR(copy_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let flags = if topmost {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(menu, flags, MENU_TOPMOST, PCWSTR(top_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_CLOSE, PCWSTR(close_label.as_ptr()));

        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        // The window has to own the foreground before the menu is tracked,
        // otherwise the menu dismisses itself right away.
        let _ = SetForegroundWindow(window);
        let selected = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            cursor.x,
            cursor.y,
            None,
            window,
            None,
        );
        let _ = DestroyMenu(menu);

        match selected.0 as usize {
            MENU_SAVE => save(window),
            MENU_COPY => copy(),
            MENU_TOPMOST => toggle_topmost(window),
            MENU_CLOSE => {
                let _ = DestroyWindow(window);
            }
            _ => {}
        }
    }
}

/// Switches the window between "always on top" and "normal".
fn toggle_topmost(window: HWND) {
    let topmost = with_window(|state| {
        state.topmost = !state.topmost;
        state.topmost
    })
    .unwrap_or(true);

    // SAFETY: the window is valid.
    let _ = unsafe {
        SetWindowPos(
            window,
            Some(if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            }),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
}

/// Copies the picture to the clipboard.
fn copy() {
    let Some(image) = with_window(|state| state.source.to_image()) else {
        return;
    };

    if let Err(error) = crate::win::clipboard::copy_bgra_to_clipboard(&image) {
        eprintln!("[snapall] warning: the picture could not be copied: {error}");
    }
}

/// Writes the picture into the configured save directory.
fn save(window: HWND) {
    let settings = crate::win::registry::Settings::load();

    // The thumbnail appears on the monitor the floating window is on, which is
    // where the user is looking.
    let mut rect = RECT::default();
    // SAFETY: the window is valid and the rectangle is a valid out-parameter.
    let _ = unsafe { GetWindowRect(window, &mut rect) };

    let Some((image, process_name)) = with_window(|state| {
        (state.source.to_image(), state.process_name.clone())
    }) else {
        return;
    };

    match crate::pipeline::publish_image(&image, &process_name, &settings, rect) {
        Ok(path) => {
            eprintln!("[snapall] saved {}", path.display());
        }
        Err(error) => {
            eprintln!("[snapall] warning: the screenshot could not be saved: {error}");
        }
    }
}

/// A NUL-terminated UTF-16 copy of `text`.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
