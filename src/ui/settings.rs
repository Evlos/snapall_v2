//! The settings window.
//!
//! The window is a native Win32 dialog, because GPUI 0.3.0 has no text input
//! element. It offers the same settings as the original app: where the
//! screenshots are saved, the JPEG quality, the colour of the annotations,
//! the two hotkeys, and the three switches.
//!
//! The dialog runs on its own thread and blocks until it is closed, so that
//! the app can apply the result.

use crate::win::registry::{Settings, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
use anyhow::Result;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetSysColorBrush, SYS_COLOR_INDEX};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CHOOSECOLORW, CC_FULLOPEN, CC_RGBINIT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MapVirtualKeyW, SetFocus, MAP_VIRTUAL_KEY_TYPE,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetDlgItem, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, PostQuitMessage, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CW_USEDEFAULT,
    ES_AUTOHSCROLL, ES_NUMBER, GWLP_USERDATA, HMENU, MSG, SW_SHOW, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER, WM_KEYDOWN, WM_SYSKEYDOWN, WNDCLASSW, WS_CHILD, WS_EX_DLGMODALFRAME,
    WS_EX_TOPMOST, WS_OVERLAPPED, WS_POPUP, WS_VISIBLE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

/// Class name of the settings window.
const WINDOW_CLASS: &str = "SnapAllV2SettingsWindow";

/// Control ids.
const ID_SAVE_ROOT: usize = 100;
const ID_SAVE_ROOT_PICK: usize = 101;
const ID_QUALITY: usize = 102;
const ID_MARK_COLOR: usize = 103;
const ID_REGION_HOTKEY: usize = 104;
const ID_ACTIVE_HOTKEY: usize = 105;
const ID_PROCESS_FOLDER: usize = 106;
const ID_ELEVATE: usize = 107;
const ID_AUTO_COPY: usize = 108;

/// The result of the dialog, shared between the dialog thread and the caller.
static RESULT: Mutex<Option<Settings>> = Mutex::new(None);

/// Whether the dialog thread is still running.
static DIALOG_ALIVE: AtomicBool = AtomicBool::new(false);

/// The state of the settings window.
struct DialogState {
    settings: Settings,
    /// The hotkey the user is currently recording, if any.
    recording: Option<usize>,
    /// The hotkeys that were recorded.
    region_hotkey: (u32, u32),
    active_hotkey: (u32, u32),
    /// The colours the user picked in the colour dialog.
    custom_colors: [COLORREF; 16],
}

/// Opens the settings window and returns the new settings.
///
/// Returns `None` when the user cancels the dialog.
pub fn show() -> Option<Settings> {
    *RESULT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    DIALOG_ALIVE.store(true, Ordering::SeqCst);

    // The dialog runs on its own thread, so that the GPUI thread is not
    // blocked while the dialog is open.
    let handle = std::thread::spawn(|| {
        if let Err(error) = run() {
            eprintln!("[snapall] warning: the settings window failed: {error}");
        }
    });

    // Wait for the dialog to finish.
    loop {
        let taken = RESULT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(value) = taken {
            DIALOG_ALIVE.store(false, Ordering::SeqCst);
            let _ = handle.join();
            return Some(value);
        }
        if !DIALOG_ALIVE.load(Ordering::SeqCst) {
            // The dialog thread is gone; it either wrote a result already or
            // it failed.
            let _ = handle.join();
            return RESULT
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

/// Creates the window and runs its message loop.
fn run() -> Result<()> {
    let result = unsafe { run_inner() };
    DIALOG_ALIVE.store(false, Ordering::SeqCst);
    result
}

/// The actual window creation and message loop.
unsafe fn run_inner() -> Result<()> {
    let instance: HINSTANCE = GetModuleHandleW(None)?.into();

    let title = wide("设置");
    let class = crate::win::class::register(
        WINDOW_CLASS,
        WNDCLASSW {
            lpfnWndProc: Some(settings_window_proc),
            hInstance: instance,
            hbrBackground: GetSysColorBrush(SYS_COLOR_INDEX(15)), // COLOR_BTNFACE
            ..Default::default()
        },
    )?;

    let settings = Settings::load();
    let state = Box::new(DialogState {
        settings: settings.clone(),
        recording: None,
        region_hotkey: (settings.region_mods, settings.region_vk),
        active_hotkey: (settings.active_mods, settings.active_vk),
        custom_colors: [COLORREF(0); 16],
    });

    let owner = CreateWindowExW(
        WS_EX_DLGMODALFRAME | WS_EX_TOPMOST,
        class.name(),
        PCWSTR(title.as_ptr()),
        WS_OVERLAPPED | WS_POPUP,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        460,
        400,
        None,
        None,
        Some(instance),
        None,
    )?;
    let owner = HWND(owner.0);
    SetWindowLongPtrW(owner, GWLP_USERDATA, Box::into_raw(state) as isize);

    create_controls(owner)?;
    // The controls only exist after they have been created, so this is where
    // they get their values.
    fill_controls(owner);

    // Centre the window on the screen.
    center(owner);

    unsafe {
        let _ = ShowWindow(owner, SW_SHOW);
        let _ = SetForegroundWindow(owner);
    }

    let mut message = MSG::default();
    loop {
        let result = GetMessageW(&mut message, None, 0, 0);
        if result.0 <= 0 {
            break;
        }

        // While a hotkey is being recorded, the key press is consumed here
        // instead of being dispatched. The keys of a child control never reach
        // the dialog window itself, so the message loop of the dialog is the
        // only place where they can be picked up.
        if is_recording(owner) && matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
            unsafe { record_hotkey(owner, &message) };
            continue;
        }

        let _ = TranslateMessage(&message);
        DispatchMessageW(&message);
    }

    Ok(())
}

/// Creates the child controls of the dialog.
unsafe fn create_controls(owner: HWND) -> Result<()> {
    let instance: HINSTANCE = GetModuleHandleW(None)?.into();

    fn create(
        instance: HINSTANCE,
        owner: HWND,
        class: &str,
        text: &str,
        style: i32,
        id: usize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> Result<HWND> {
        let class = wide(class);
        let text = wide(text);
        let handle = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(text.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style as u32),
                x,
                y,
                w,
                h,
                Some(owner),
                Some(HMENU(id as *mut core::ffi::c_void)),
                Some(instance),
                None,
            )
        }?;
        Ok(HWND(handle.0))
    }

    // Save root.
    create(instance, owner, "STATIC", "保存目录", 0, 0, 16, 16, 80, 20)?;
    create(
        instance,
        owner,
        "EDIT",
        "",
        ES_AUTOHSCROLL,
        ID_SAVE_ROOT,
        100,
        14,
        240,
        24,
    )?;
    create(
        instance,
        owner,
        "BUTTON",
        "浏览...",
        BS_PUSHBUTTON,
        ID_SAVE_ROOT_PICK,
        348,
        14,
        80,
        26,
    )?;

    // JPEG quality.
    create(instance, owner, "STATIC", "JPEG 质量", 0, 0, 16, 52, 80, 20)?;
    create(
        instance,
        owner,
        "EDIT",
        "",
        ES_AUTOHSCROLL | ES_NUMBER,
        ID_QUALITY,
        100,
        50,
        60,
        24,
    )?;

    // Mark colour.
    create(instance, owner, "STATIC", "标注颜色", 0, 0, 16, 88, 80, 20)?;
    create(
        instance,
        owner,
        "BUTTON",
        "选择颜色...",
        BS_PUSHBUTTON,
        ID_MARK_COLOR,
        100,
        86,
        120,
        26,
    )?;

    // Hotkeys.
    create(
        instance,
        owner,
        "STATIC",
        "区域截图快捷键",
        0,
        0,
        16,
        130,
        100,
        20,
    )?;
    create(
        instance,
        owner,
        "BUTTON",
        "",
        BS_PUSHBUTTON,
        ID_REGION_HOTKEY,
        130,
        128,
        200,
        26,
    )?;
    create(
        instance,
        owner,
        "STATIC",
        "活动窗口快捷键",
        0,
        0,
        16,
        166,
        100,
        20,
    )?;
    create(
        instance,
        owner,
        "BUTTON",
        "",
        BS_PUSHBUTTON,
        ID_ACTIVE_HOTKEY,
        130,
        164,
        200,
        26,
    )?;

    // Switches.
    create(
        instance,
        owner,
        "BUTTON",
        "按进程名分文件夹",
        BS_AUTOCHECKBOX,
        ID_PROCESS_FOLDER,
        16,
        206,
        200,
        22,
    )?;
    create(
        instance,
        owner,
        "BUTTON",
        "以管理员身份启动",
        BS_AUTOCHECKBOX,
        ID_ELEVATE,
        16,
        234,
        200,
        22,
    )?;
    create(
        instance,
        owner,
        "BUTTON",
        "保存后同时复制到剪贴板",
        BS_AUTOCHECKBOX,
        ID_AUTO_COPY,
        16,
        262,
        240,
        22,
    )?;

    // Buttons.
    create(
        instance,
        owner,
        "BUTTON",
        "确定",
        BS_PUSHBUTTON,
        1,
        250,
        306,
        90,
        30,
    )?;
    create(
        instance,
        owner,
        "BUTTON",
        "取消",
        BS_PUSHBUTTON,
        2,
        350,
        306,
        90,
        30,
    )?;

    Ok(())
}

/// Fills the controls with the current values.
unsafe fn fill_controls(owner: HWND) {
    let Some(state) = (unsafe { state_of(owner) }) else {
        return;
    };

    unsafe {
        set_text(get_child(owner, ID_SAVE_ROOT), &state.settings.save_root);
        set_text(
            get_child(owner, ID_QUALITY),
            &state.settings.jpeg_quality.to_string(),
        );
        set_text(
            get_child(owner, ID_REGION_HOTKEY),
            &format_hotkey(state.region_hotkey),
        );
        set_text(
            get_child(owner, ID_ACTIVE_HOTKEY),
            &format_hotkey(state.active_hotkey),
        );
        set_check(
            get_child(owner, ID_PROCESS_FOLDER),
            state.settings.use_process_folder,
        );
        set_check(get_child(owner, ID_ELEVATE), state.settings.elevate);
        set_check(
            get_child(owner, ID_AUTO_COPY),
            state.settings.auto_copy_on_save,
        );
    }
}

/// The window procedure of the settings window.
unsafe extern "system" fn settings_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        windows::Win32::UI::WindowsAndMessaging::WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            match id {
                ID_SAVE_ROOT_PICK => unsafe { pick_save_root(window) },
                ID_MARK_COLOR => unsafe { pick_mark_color(window) },
                ID_REGION_HOTKEY => unsafe { start_recording(window, ID_REGION_HOTKEY) },
                ID_ACTIVE_HOTKEY => unsafe { start_recording(window, ID_ACTIVE_HOTKEY) },
                1 => unsafe { apply(window) },
                2 => unsafe { cancel(window) },
                _ => {}
            }
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_CLOSE => {
            unsafe {
                *RESULT
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Starts recording a hotkey for the given control.
unsafe fn start_recording(window: HWND, control: usize) {
    if let Some(state) = unsafe { state_of_mut(window) } {
        state.recording = Some(control);
        unsafe { set_text(get_child(window, control), "按下快捷键...") };

        // The button takes the focus, so that the key press is delivered to
        // this thread and can be picked up by the message loop.
        let button = get_child(window, control);
        if !button.is_invalid() {
            // SAFETY: the button belongs to this thread and is alive.
            let _ = unsafe { SetFocus(Some(button)) };
        }
    }
}

/// Whether a hotkey is being recorded right now.
fn is_recording(window: HWND) -> bool {
    unsafe { state_of(window) }.is_some_and(|state| state.recording.is_some())
}

/// Records the key of a key message.
///
/// The escape key cancels the recording, every other key is the new hotkey.
unsafe fn record_hotkey(window: HWND, message: &MSG) {
    let Some(state) = (unsafe { state_of_mut(window) }) else {
        return;
    };
    let Some(control) = state.recording else {
        return;
    };

    // The virtual key code is in the low byte of the message parameters.
    let virtual_key = (message.lParam.0 & 0xFF) as u32;

    if virtual_key == 0x1B {
        // The escape key cancels the recording.
        state.recording = None;
        let hotkey = if control == ID_REGION_HOTKEY {
            state.region_hotkey
        } else {
            state.active_hotkey
        };
        unsafe { set_text(get_child(window, control), &format_hotkey(hotkey)) };
        return;
    }

    // The modifier keys alone are not a hotkey.
    if matches!(virtual_key, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0x14) {
        return;
    }

    let mut mods = 0u32;
    // SAFETY: GetKeyState only reads the keyboard state.
    unsafe {
        if GetKeyState(0x10) < 0 {
            mods |= MOD_SHIFT;
        }
        if GetKeyState(0x11) < 0 {
            mods |= MOD_CONTROL;
        }
        if GetKeyState(0x12) < 0 {
            mods |= MOD_ALT;
        }
        if GetKeyState(0x5B) < 0 || GetKeyState(0x5C) < 0 {
            mods |= MOD_WIN;
        }
    }

    if control == ID_REGION_HOTKEY {
        state.region_hotkey = (mods, virtual_key);
    } else {
        state.active_hotkey = (mods, virtual_key);
    }
    state.recording = None;

    let hotkey = if control == ID_REGION_HOTKEY {
        state.region_hotkey
    } else {
        state.active_hotkey
    };
    unsafe { set_text(get_child(window, control), &format_hotkey(hotkey)) };
}

/// Opens the folder picker for the save directory.
unsafe fn pick_save_root(window: HWND) {
    let mut info: BROWSEINFOW = std::mem::zeroed();
    let title = wide("选择截图保存目录");
    info.hwndOwner = window;
    info.lpszTitle = PCWSTR(title.as_ptr());
    info.ulFlags = BIF_RETURNONLYFSDIRS;

    let pidl = SHBrowseForFolderW(&info);
    if pidl.is_null() {
        return;
    }
    let mut path = [0u16; 260];
    if SHGetPathFromIDListW(pidl, &mut path).as_bool() {
        let text = wide_to_string(&path);
        unsafe { set_text(get_child(window, ID_SAVE_ROOT), &text) };
    }
    // SAFETY: the item id list came from the shell and is freed with it.
    unsafe {
        CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
    }
}

/// Opens the colour picker for the annotation colour.
unsafe fn pick_mark_color(window: HWND) {
    let Some(state) = (unsafe { state_of_mut(window) }) else {
        return;
    };

    let mut chooser = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: window,
        rgbResult: COLORREF(state.settings.mark_color),
        lpCustColors: state.custom_colors.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };

    // SAFETY: the structure is filled in completely before the call.
    if unsafe { ChooseColorW(&mut chooser) }.as_bool() {
        state.settings.mark_color = chooser.rgbResult.0;
    }
}

/// Opens the colour picker and returns the colour the user chose.
///
/// Returns `None` when the picker was cancelled. The call blocks until the
/// picker is closed, so it belongs on a thread of its own.
pub fn pick_color(owner: HWND, color: u32) -> Option<u32> {
    let mut custom = [COLORREF(0); 16];
    let mut chooser = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: COLORREF(color),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };

    // SAFETY: the structure is filled in completely before the call.
    if unsafe { ChooseColorW(&mut chooser) }.as_bool() {
        Some(chooser.rgbResult.0)
    } else {
        None
    }
}

/// Reads the controls back and saves the settings.
unsafe fn apply(window: HWND) {
    let Some(state) = (unsafe { state_of(window) }) else {
        return;
    };

    let mut settings = state.settings.clone();

    // Save root.
    let root = unsafe { text_of(get_child(window, ID_SAVE_ROOT)) };
    if !root.trim().is_empty() {
        settings.save_root = root.trim().to_string();
    }

    // JPEG quality.
    if let Ok(quality) = unsafe { text_of(get_child(window, ID_QUALITY)) }
        .trim()
        .parse::<i64>()
    {
        settings.jpeg_quality = quality.clamp(1, 100) as u8;
    }

    settings.use_process_folder = unsafe { check_of(get_child(window, ID_PROCESS_FOLDER)) };
    settings.elevate = unsafe { check_of(get_child(window, ID_ELEVATE)) };
    settings.auto_copy_on_save = unsafe { check_of(get_child(window, ID_AUTO_COPY)) };

    settings.region_mods = state.region_hotkey.0;
    settings.region_vk = state.region_hotkey.1;
    settings.active_mods = state.active_hotkey.0;
    settings.active_vk = state.active_hotkey.1;

    if let Err(error) = settings.save() {
        eprintln!("[snapall] warning: the settings could not be saved: {error}");
    }

    unsafe {
        *RESULT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(settings);
        PostQuitMessage(0);
    }
}

/// Closes the dialog without saving.
unsafe fn cancel(_window: HWND) {
    unsafe {
        *RESULT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        PostQuitMessage(0);
    }
}

/// Borrows the state of the window.
unsafe fn state_of(window: HWND) -> Option<&'static DialogState> {
    let pointer = GetWindowLongPtrW(window, GWLP_USERDATA);
    if pointer == 0 {
        return None;
    }
    Some(unsafe { &*(pointer as *const DialogState) })
}

/// Mutably borrows the state of the window.
unsafe fn state_of_mut(window: HWND) -> Option<&'static mut DialogState> {
    let pointer = GetWindowLongPtrW(window, GWLP_USERDATA);
    if pointer == 0 {
        return None;
    }
    Some(unsafe { &mut *(pointer as *mut DialogState) })
}

/// Finds a child control.
fn get_child(owner: HWND, id: usize) -> HWND {
    // SAFETY: the owner window is valid.
    match unsafe { GetDlgItem(Some(owner), id as i32) } {
        Ok(handle) => handle,
        Err(_) => HWND(std::ptr::null_mut()),
    }
}

/// Sets the text of a control.
unsafe fn set_text(control: HWND, text: &str) {
    let text = wide(text);
    let _ = unsafe { SetWindowTextW(control, PCWSTR(text.as_ptr())) };
}

/// Reads the text of a control.
unsafe fn text_of(control: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(control) };
    if length <= 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length as usize + 1];
    unsafe {
        GetWindowTextW(control, &mut buffer);
    }
    wide_to_string(&buffer)
}

/// Sets the check state of a checkbox.
unsafe fn set_check(control: HWND, checked: bool) {
    unsafe {
        SendMessageW(
            control,
            BM_SETCHECK,
            Some(WPARAM(if checked { 1 } else { 0 })),
            Some(LPARAM(0)),
        );
    }
}

/// Reads the check state of a checkbox.
unsafe fn check_of(control: HWND) -> bool {
    let result = unsafe { SendMessageW(control, BM_GETCHECK, None, Some(LPARAM(0))) };
    result.0 == 1
}

/// Formats a hotkey for display, for example "Alt+Shift+F".
fn format_hotkey((mods, key): (u32, u32)) -> String {
    let mut parts = Vec::new();
    if mods & MOD_CONTROL != 0 {
        parts.push("Ctrl");
    }
    if mods & MOD_ALT != 0 {
        parts.push("Alt");
    }
    if mods & MOD_SHIFT != 0 {
        parts.push("Shift");
    }
    if mods & MOD_WIN != 0 {
        parts.push("Win");
    }

    let name = key_name(key);
    if name.is_empty() {
        return parts.join("+");
    }
    parts.push(&name);
    parts.join("+")
}

/// The name of a virtual key, for the hotkey display.
fn key_name(key: u32) -> String {
    if (0x41..=0x5A).contains(&key) {
        return ((key as u8) as char).to_string();
    }
    match key {
        0x2C => "PrintScreen".into(),
        0x70..=0x7B => format!("F{}", key - 0x6F),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x1B => "Esc".into(),
        0x09 => "Tab".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        _ => {
            // Anything else is shown as its translated character, which at
            // least tells the user roughly which key it is.
            // SAFETY: MapVirtualKeyW only translates a key code.
            let name = unsafe { MapVirtualKeyW(key, MAP_VIRTUAL_KEY_TYPE(0)) };
            if name == 0 {
                String::new()
            } else {
                (name as u8 as char).to_string()
            }
        }
    }
}

/// Centres the window on the screen.
unsafe fn center(window: HWND) {
    let mut rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
    }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let screen = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
        )
    };
    let screen_height = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
        )
    };
    unsafe {
        let _ = SetWindowPos(
            window,
            None,
            (screen - width) / 2,
            (screen_height - height) / 2,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Converts a Rust string into a wide string with a null terminator.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Converts a wide string into a Rust string.
fn wide_to_string(buffer: &[u16]) -> String {
    let text: Vec<u16> = buffer.iter().copied().take_while(|c| *c != 0).collect();
    String::from_utf16_lossy(&text)
}
