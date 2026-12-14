//! The settings window.
//!
//! The window is a real Win32 dialog: the template is a `DIALOGEX`
//! resource, so the system draws the frame, the title bar and the buttons
//! itself, scales the whole layout with the DPI of the monitor the dialog
//! is on, and provides the keyboard handling (Tab, Enter, Esc). The two
//! hotkey buttons capture their keys through `SetWindowSubclass`, the
//! component the original app used as well.
//!
//! The dialog runs on a thread of its own and hands the result over a
//! channel, so that the GPUI thread is never blocked by it.

use crate::win::registry::{
    color_name, format_hotkey, Settings, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
};
use anyhow::Result;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HBRUSH};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CHOOSECOLORW, CC_FULLOPEN, CC_RGBINIT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus};
use windows::Win32::UI::Shell::{
    DefSubclassProc, FileOpenDialog, IFileDialog, RemoveWindowSubclass, SetWindowSubclass,
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateDialogParamW, DestroyWindow, DispatchMessageW, GetDlgItem, GetDlgItemTextW, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, IsDialogMessageW, IsWindow, MessageBoxW, PostQuitMessage,
    SendMessageW, SetDlgItemTextW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, BM_GETCHECK, BM_SETCHECK, DLGC_WANTALLKEYS,
    GWLP_USERDATA, MB_ICONWARNING, MB_OK, MSG, SW_SHOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_GETDLGCODE, WM_INITDIALOG, WM_KEYDOWN,
    WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// The id of the dialog template in the resource file.
const IDD_SETTINGS: u16 = 200;

/// The ids of the controls of the dialog.
///
/// They are the same numbers as in the resource file, where the test in
/// `src/tests.rs` checks that the two stay in step.
const ID_SAVE_ROOT: i32 = 100;
const ID_SAVE_ROOT_PICK: i32 = 101;
const ID_QUALITY: i32 = 102;
const ID_MARK_COLOR: i32 = 103;
const ID_REGION_HOTKEY: i32 = 104;
const ID_ACTIVE_HOTKEY: i32 = 105;
const ID_PROCESS_FOLDER: i32 = 106;
const ID_ELEVATE: i32 = 107;
const ID_AUTO_COPY: i32 = 108;
const ID_DEFAULTS: i32 = 109;
const ID_MARK_SWATCH: i32 = 110;
const ID_EXCLUDE_FRAME: i32 = 111;
const ID_PLAY_SOUND: i32 = 112;

/// The ids of the labels of the dialog.
///
/// The captions are set at runtime, so that the resource file stays free of
/// the encoding traps of the Chinese text.
const ID_LBL_SAVE_ROOT: i32 = 120;
const ID_LBL_QUALITY: i32 = 121;
const ID_LBL_MARK_COLOR: i32 = 122;
const ID_LBL_REGION: i32 = 123;
const ID_LBL_ACTIVE: i32 = 124;

/// The ids of the two buttons at the bottom of the dialog.
///
/// They are the standard ids, so that the system gives the dialog its
/// usual keyboard behaviour: Enter confirms it, Esc cancels it.
const ID_OK: i32 = 1;
const ID_CANCEL: i32 = 2;

/// The state of the dialog.
struct DialogState {
    settings: Settings,
    /// The hotkey the user is currently recording, if any.
    recording: Option<i32>,
    /// The hotkeys that were recorded.
    region_hotkey: (u32, u32),
    active_hotkey: (u32, u32),
    /// The colours the user picked in the colour dialog.
    custom_colors: [COLORREF; 16],
    /// The brush that paints the colour swatch.
    swatch_brush: HBRUSH,
    /// Whether the user confirmed the dialog.
    accepted: bool,
}

/// Opens the settings window.
///
/// The new settings are sent over the returned channel when the dialog is
/// closed; `None` means that the user cancelled it. The caller is not
/// blocked while the dialog is open.
pub fn open() -> async_channel::Receiver<Option<Settings>> {
    let (sender, receiver) = async_channel::bounded(1);

    // The dialog runs on its own thread, so that the GPUI thread is not
    // blocked while the dialog is open.
    if let Err(error) = std::thread::Builder::new()
        .name("snapall-settings".to_string())
        .spawn(move || {
            if let Err(error) = run(sender) {
                eprintln!("[snapall] warning: the settings window failed: {error}");
            }
        })
    {
        eprintln!("[snapall] warning: the settings thread could not be started: {error}");
    }

    receiver
}

/// Creates the dialog and runs its message loop.
fn run(sender: async_channel::Sender<Option<Settings>>) -> Result<()> {
    // The shell dialog needs COM; this thread is the one that opens it.
    // SAFETY: the thread is not initialised yet.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };

    // The common controls have to be initialised before the dialog is
    // created, so that the buttons are the themed ones.
    // SAFETY: the structure is filled in completely before the call.
    unsafe {
        let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        });
    }

    unsafe { run_inner(sender) }
}

/// The actual dialog creation and message loop.
unsafe fn run_inner(sender: async_channel::Sender<Option<Settings>>) -> Result<()> {
    let instance: HINSTANCE = GetModuleHandleW(None)?.into();

    let settings = Settings::load();
    let state = Box::new(DialogState {
        settings: settings.clone(),
        recording: None,
        region_hotkey: (settings.region_mods, settings.region_vk),
        active_hotkey: (settings.active_mods, settings.active_vk),
        custom_colors: [COLORREF(0); 16],
        swatch_brush: HBRUSH::default(),
        accepted: false,
    });
    let state_pointer = Box::into_raw(state);

    // SAFETY: the template is in the resource file of this program, and the
    // dialog procedure is a plain function pointer.
    let dialog = match unsafe {
        CreateDialogParamW(
            Some(instance),
            resource_id(IDD_SETTINGS),
            None,
            Some(dialog_proc),
            LPARAM(state_pointer as isize),
        )
    } {
        Ok(dialog) => dialog,
        Err(error) => {
            // SAFETY: the state was allocated by `Box::into_raw` above.
            drop(unsafe { Box::from_raw(state_pointer) });
            return Err(error.into());
        }
    };

    // The dialog is created without the visible flag, so that it can be
    // centred first.
    unsafe {
        center(dialog);
        let _ = ShowWindow(dialog, SW_SHOW);
        let _ = SetForegroundWindow(dialog);
    }

    let mut message = MSG::default();
    loop {
        // SAFETY: the message is a valid out-parameter.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            break;
        }

        // The dialog manager gets the keyboard first: it moves the focus
        // with Tab, lets Enter press the default button and Esc cancel.
        // SAFETY: the message belongs to this thread.
        if unsafe { IsDialogMessageW(dialog, &message) }.as_bool() {
            continue;
        }

        // SAFETY: the message belongs to this thread.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    // The dialog is closed: take the state back and hand the result over.
    // SAFETY: the state was allocated by `Box::into_raw` and the dialog is
    // gone, so nothing refers to it any more.
    let state = unsafe { Box::from_raw(state_pointer) };
    if !state.swatch_brush.is_invalid() {
        // SAFETY: the brush is not selected into any device context.
        let _ = unsafe { DeleteObject(state.swatch_brush.into()) };
    }
    let _ = sender.try_send(if state.accepted {
        Some(state.settings.clone())
    } else {
        None
    });

    Ok(())
}

/// The procedure of the dialog.
unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            // The state was handed over when the dialog was created.
            let state = lparam.0 as *mut DialogState;
            // SAFETY: the pointer was handed over by `run_inner`.
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, state as isize) };
            // SAFETY: the state is alive for as long as the dialog is.
            unsafe { init_dialog(dialog, &mut *state) };
            1
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            // The state has to be there, otherwise the dialog is broken.
            // SAFETY: the pointer belongs to this dialog.
            if unsafe { state_pointer(dialog) }.is_null() {
                return 0;
            }
            match id {
                ID_SAVE_ROOT_PICK => unsafe { pick_save_root(dialog) },
                ID_MARK_COLOR => unsafe { pick_mark_color(dialog) },
                ID_REGION_HOTKEY | ID_ACTIVE_HOTKEY => unsafe { start_recording(dialog, id) },
                ID_DEFAULTS => unsafe { restore_defaults(dialog) },
                ID_OK => unsafe { apply(dialog) },
                ID_CANCEL => unsafe { cancel(dialog) },
                _ => {}
            }
            1
        }
        WM_CTLCOLORSTATIC => {
            // The colour swatch is painted with the current annotation
            // colour.
            let control = HWND(lparam.0 as *mut core::ffi::c_void);
            if control == get_child(dialog, ID_MARK_SWATCH) {
                // SAFETY: the state belongs to this dialog.
                if let Some(state) = unsafe { state_of(dialog) } {
                    if !state.swatch_brush.is_invalid() {
                        return state.swatch_brush.0 as isize;
                    }
                }
            }
            0
        }
        WM_CLOSE => {
            // The window was closed with the button of the title bar: that
            // means the user wants to cancel.
            unsafe { cancel(dialog) };
            1
        }
        WM_DESTROY => {
            // SAFETY: the state belongs to this dialog.
            unsafe { remove_subclasses(dialog) };
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => 0,
    }
}

/// Fills the controls of the dialog with the current values.
unsafe fn init_dialog(dialog: HWND, state: &mut DialogState) {
    // The title of the window and the captions of the labels and of the
    // buttons are set here, so that the resource file only holds the
    // layout and stays free of the encoding traps of the Chinese text.
    set_title(dialog, "设置");
    set_text(dialog, ID_LBL_SAVE_ROOT, "保存目录：");
    set_text(dialog, ID_LBL_QUALITY, "JPEG 质量：");
    set_text(dialog, ID_LBL_MARK_COLOR, "标注颜色：");
    set_text(dialog, ID_LBL_REGION, "区域截图快捷键：");
    set_text(dialog, ID_LBL_ACTIVE, "活动窗口快捷键：");
    set_text(dialog, ID_SAVE_ROOT_PICK, "浏览...");
    set_text(dialog, ID_PROCESS_FOLDER, "按进程名分文件夹");
    set_text(dialog, ID_ELEVATE, "以管理员身份启动");
    set_text(dialog, ID_AUTO_COPY, "保存后同时复制到剪贴板");
    set_text(dialog, ID_EXCLUDE_FRAME, "截图不含标题栏和边框");
    set_text(dialog, ID_PLAY_SOUND, "截图后播放声音");
    set_text(dialog, ID_DEFAULTS, "恢复默认");
    set_text(dialog, ID_OK, "确定");
    set_text(dialog, ID_CANCEL, "取消");

    fill_dialog(dialog, state);

    // The hotkey buttons need the keys that are pressed while they have the
    // focus. A subclass on the button itself is the way to get them: the
    // keys of a child control never reach the dialog window.
    let state_pointer = state as *mut DialogState;
    for id in [ID_REGION_HOTKEY, ID_ACTIVE_HOTKEY] {
        let button = get_child(dialog, id);
        if !button.is_invalid() {
            // SAFETY: the button is alive, and the subclass procedure is a
            // plain function pointer.
            unsafe {
                let _ = SetWindowSubclass(
                    button,
                    Some(hotkey_subclass),
                    id as usize,
                    state_pointer as usize,
                );
            }
        }
    }
}

/// The subclass procedure of the two hotkey buttons.
///
/// While a hotkey is being recorded, the button takes every key: the dialog
/// manager must not swallow it, and the key must not reach the default
/// button either.
unsafe extern "system" fn hotkey_subclass(
    button: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    reference: usize,
) -> LRESULT {
    // SAFETY: the state was handed over when the subclass was set.
    let Some(state) = (unsafe { state_of_pointer(reference) }) else {
        return unsafe { DefSubclassProc(button, message, wparam, lparam) };
    };

    match message {
        WM_GETDLGCODE => {
            if state.recording.is_some() {
                // Take every key, so that the dialog manager leaves it alone.
                return LRESULT(DLGC_WANTALLKEYS as isize);
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if state.recording.is_some() {
                // The virtual key code is the message's wParam.
                unsafe { record_hotkey(state, button, (wparam.0 & 0xFF) as u32) };
                return LRESULT(0);
            }
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if state.recording.is_some() {
                // The button must not see the key come up either: it would
                // press itself.
                return LRESULT(0);
            }
        }
        _ => {}
    }

    // SAFETY: the button is alive.
    unsafe { DefSubclassProc(button, message, wparam, lparam) }
}

/// Removes the subclasses of the two hotkey buttons.
///
/// The buttons are destroyed before the dialog is, so the handles can be
/// invalid already.
unsafe fn remove_subclasses(dialog: HWND) {
    for id in [ID_REGION_HOTKEY, ID_ACTIVE_HOTKEY] {
        let button = get_child(dialog, id);
        if !button.is_invalid() && unsafe { IsWindow(Some(button)) }.as_bool() {
            // SAFETY: the subclass was set for this button.
            unsafe {
                let _ = RemoveWindowSubclass(button, Some(hotkey_subclass), id as usize);
            }
        }
    }
}

/// Starts recording a hotkey for the given control.
unsafe fn start_recording(dialog: HWND, id: i32) {
    let Some(state) = (unsafe { state_of(dialog) }) else {
        return;
    };

    state.recording = Some(id);
    set_text(dialog, id, "按下快捷键...");

    // The button takes the focus, so that the key press is delivered to it.
    let button = get_child(dialog, id);
    if !button.is_invalid() {
        // SAFETY: the button belongs to this thread and is alive.
        let _ = unsafe { SetFocus(Some(button)) };
    }
}

/// Records the key of a key message.
///
/// The escape key cancels the recording, every other key is the new hotkey.
unsafe fn record_hotkey(state: &mut DialogState, button: HWND, virtual_key: u32) {
    let Some(control) = state.recording else {
        return;
    };

    if virtual_key == 0x1B {
        // The escape key cancels the recording.
        state.recording = None;
        let hotkey = if control == ID_REGION_HOTKEY {
            state.region_hotkey
        } else {
            state.active_hotkey
        };
        set_text_of(button, &format_hotkey(hotkey));
        return;
    }

    // The modifier keys alone are not a hotkey, and Enter and Space belong
    // to the dialog.
    if matches!(virtual_key, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0x14 | 0x0D | 0x20) {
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
    set_text_of(button, &format_hotkey(hotkey));
}

/// Opens the folder picker for the save directory.
unsafe fn pick_save_root(dialog: HWND) {
    // The shell dialog needs COM; the dialog thread initialises it.
    let file_dialog: IFileDialog = match CoCreateInstance(
        &FileOpenDialog,
        None,
        windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
    ) {
        Ok(dialog) => dialog,
        Err(error) => {
            eprintln!("[snapall] warning: the folder picker could not be created: {error}");
            return;
        }
    };

    let options = file_dialog.GetOptions().unwrap_or_default();
    let _ = file_dialog.SetOptions(
        options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
    );

    // SAFETY: the dialog is owned by this thread.
    if unsafe { file_dialog.Show(Some(dialog)) }.is_err() {
        // The user cancelled the dialog.
        return;
    }

    let item = match unsafe { file_dialog.GetResult() } {
        Ok(item) => item,
        Err(error) => {
            eprintln!("[snapall] warning: the folder picker failed: {error}");
            return;
        }
    };

    let path = match unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) } {
        Ok(path) => path,
        Err(error) => {
            eprintln!("[snapall] warning: the folder could not be read: {error}");
            return;
        }
    };

    let text = path.to_string().unwrap_or_default();
    // SAFETY: the shell allocated the string with the task allocator.
    unsafe { CoTaskMemFree(Some(path.0 as *const core::ffi::c_void)) };

    unsafe { set_text(dialog, ID_SAVE_ROOT, &text) };
}

/// Opens the colour picker for the annotation colour.
unsafe fn pick_mark_color(dialog: HWND) {
    let Some(state) = (unsafe { state_of(dialog) }) else {
        return;
    };

    let mut chooser = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: dialog,
        rgbResult: COLORREF(state.settings.mark_color),
        lpCustColors: state.custom_colors.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };

    // SAFETY: the structure is filled in completely before the call.
    if unsafe { ChooseColorW(&mut chooser) }.as_bool() {
        state.settings.mark_color = chooser.rgbResult.0;
        unsafe { update_swatch(dialog, state) };
        unsafe { update_color_caption(dialog, state) };
    }
}

/// Opens the colour picker and returns the colour the user chose.
///
/// Returns `None` when the picker is cancelled. The call blocks until the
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
unsafe fn apply(dialog: HWND) {
    // The hotkeys live in the state, the rest is read from the controls.
    // SAFETY: the state belongs to this dialog.
    let (region_hotkey, active_hotkey, mut settings) = {
        let Some(state) = (unsafe { state_of(dialog) }) else {
            return;
        };
        (
            state.region_hotkey,
            state.active_hotkey,
            state.settings.clone(),
        )
    };

    // Save root.
    let root = unsafe { text_of(dialog, ID_SAVE_ROOT) };
    if !root.trim().is_empty() {
        settings.save_root = root.trim().to_string();
    }

    // JPEG quality.
    if let Ok(quality) = unsafe { text_of(dialog, ID_QUALITY) }
        .trim()
        .parse::<i64>()
    {
        settings.jpeg_quality = quality.clamp(1, 100) as u8;
    }

    settings.use_process_folder = unsafe { check_of(dialog, ID_PROCESS_FOLDER) };
    settings.elevate = unsafe { check_of(dialog, ID_ELEVATE) };
    settings.auto_copy_on_save = unsafe { check_of(dialog, ID_AUTO_COPY) };
    settings.exclude_frame = unsafe { check_of(dialog, ID_EXCLUDE_FRAME) };
    settings.play_sound = unsafe { check_of(dialog, ID_PLAY_SOUND) };

    settings.region_mods = region_hotkey.0;
    settings.region_vk = region_hotkey.1;
    settings.active_mods = active_hotkey.0;
    settings.active_vk = active_hotkey.1;

    // The two hotkeys have to be different, otherwise one of them can never
    // be pressed.
    if settings.region_vk != 0
        && settings.region_vk == settings.active_vk
        && settings.region_mods == settings.active_mods
    {
        warn(dialog, "两个快捷键不能相同。");
        return;
    }

    if let Err(error) = settings.save() {
        eprintln!("[snapall] warning: the settings could not be saved: {error}");
    }

    // SAFETY: the state belongs to this dialog.
    if let Some(state) = unsafe { state_of(dialog) } {
        state.settings = settings;
        state.accepted = true;
    }
    unsafe { close(dialog) };
}

/// Closes the dialog without saving.
unsafe fn cancel(dialog: HWND) {
    // SAFETY: the state belongs to this dialog.
    if let Some(state) = unsafe { state_of(dialog) } {
        state.accepted = false;
    }
    unsafe { close(dialog) };
}

/// Destroys the dialog window.
unsafe fn close(dialog: HWND) {
    // SAFETY: the dialog belongs to this thread.
    let _ = unsafe { DestroyWindow(dialog) };
}

/// Puts the settings back to their defaults.
unsafe fn restore_defaults(dialog: HWND) {
    // SAFETY: the state belongs to this dialog.
    let Some(state) = (unsafe { state_of(dialog) }) else {
        return;
    };

    let defaults = Settings::default();
    state.settings.save_root = defaults.save_root;
    state.settings.jpeg_quality = defaults.jpeg_quality;
    state.settings.mark_color = defaults.mark_color;
    state.settings.use_process_folder = defaults.use_process_folder;
    state.settings.elevate = defaults.elevate;
    state.settings.auto_copy_on_save = defaults.auto_copy_on_save;
    state.settings.exclude_frame = defaults.exclude_frame;
    state.settings.play_sound = defaults.play_sound;
    state.region_hotkey = (defaults.region_mods, defaults.region_vk);
    state.active_hotkey = (defaults.active_mods, defaults.active_vk);

    unsafe { fill_dialog(dialog, state) };
}

/// Puts the values of the state into the controls of the dialog.
unsafe fn fill_dialog(dialog: HWND, state: &mut DialogState) {
    set_text(dialog, ID_SAVE_ROOT, &state.settings.save_root);
    set_text(
        dialog,
        ID_QUALITY,
        &state.settings.jpeg_quality.to_string(),
    );
    set_text(
        dialog,
        ID_REGION_HOTKEY,
        &format_hotkey(state.region_hotkey),
    );
    set_text(
        dialog,
        ID_ACTIVE_HOTKEY,
        &format_hotkey(state.active_hotkey),
    );
    set_check(dialog, ID_PROCESS_FOLDER, state.settings.use_process_folder);
    set_check(dialog, ID_ELEVATE, state.settings.elevate);
    set_check(dialog, ID_AUTO_COPY, state.settings.auto_copy_on_save);
    set_check(dialog, ID_EXCLUDE_FRAME, state.settings.exclude_frame);
    set_check(dialog, ID_PLAY_SOUND, state.settings.play_sound);
    update_color_caption(dialog, state);
    update_swatch(dialog, state);
}

/// Writes the name of the current colour into the colour button.
///
/// The name is shown next to the colour, so that a light colour is still
/// readable on a light background.
unsafe fn update_color_caption(dialog: HWND, state: &DialogState) {
    set_text(
        dialog,
        ID_MARK_COLOR,
        &format!("选择颜色...（{}）", color_name(state.settings.mark_color)),
    );
}

/// Creates the brush that paints the colour swatch.
unsafe fn update_swatch(dialog: HWND, state: &mut DialogState) {
    if !state.swatch_brush.is_invalid() {
        // SAFETY: the brush is not selected into any device context.
        let _ = unsafe { DeleteObject(state.swatch_brush.into()) };
    }
    // SAFETY: the colour is a valid colour reference.
    state.swatch_brush = unsafe { CreateSolidBrush(COLORREF(state.settings.mark_color)) };

    let swatch = get_child(dialog, ID_MARK_SWATCH);
    if !swatch.is_invalid() {
        // SAFETY: the control is alive.
        let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(swatch), None, true) };
    }
}

/// Shows a warning to the user.
fn warn(dialog: HWND, text: &str) {
    let text = wide(text);
    let title = wide("SnapAll");
    // SAFETY: both buffers are NUL-terminated and outlive the call.
    unsafe {
        let _ = MessageBoxW(
            Some(dialog),
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONWARNING,
        );
    }
}

/// The pointer to the state of the dialog.
///
/// The state is borrowed from the pointer for as short a time as possible,
/// so that two places never hold a borrow of it at the same time.
unsafe fn state_pointer(dialog: HWND) -> *mut DialogState {
    GetWindowLongPtrW(dialog, GWLP_USERDATA) as *mut DialogState
}

/// Borrows the state of the dialog.
///
/// The lifetime is left to the caller, so that the borrow only lasts as
/// long as it is used.
unsafe fn state_of<'a>(dialog: HWND) -> Option<&'a mut DialogState> {
    unsafe { state_pointer(dialog).as_mut() }
}

/// Borrows the state a subclass procedure was given.
unsafe fn state_of_pointer<'a>(pointer: usize) -> Option<&'a mut DialogState> {
    unsafe { (pointer as *mut DialogState).as_mut() }
}

/// Finds a child control of the dialog.
fn get_child(dialog: HWND, id: i32) -> HWND {
    // SAFETY: the dialog is valid.
    match unsafe { GetDlgItem(Some(dialog), id) } {
        Ok(handle) => handle,
        Err(_) => HWND(std::ptr::null_mut()),
    }
}

/// Sets the text of a control of the dialog.
unsafe fn set_text(dialog: HWND, id: i32, text: &str) {
    let text = wide(text);
    // SAFETY: the buffer is NUL-terminated and outlives the call.
    let _ = unsafe { SetDlgItemTextW(dialog, id, PCWSTR(text.as_ptr())) };
}

/// Sets the title of the dialog.
unsafe fn set_title(dialog: HWND, text: &str) {
    let text = wide(text);
    // SAFETY: the buffer is NUL-terminated and outlives the call.
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(dialog, PCWSTR(text.as_ptr()))
    };
}

/// Sets the text of a control.
unsafe fn set_text_of(control: HWND, text: &str) {
    let text = wide(text);
    // SAFETY: the buffer is NUL-terminated and outlives the call.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
        control,
        PCWSTR(text.as_ptr()),
    ) };
}

/// Reads the text of a control of the dialog.
unsafe fn text_of(dialog: HWND, id: i32) -> String {
    let mut buffer = vec![0u16; 512];
    // SAFETY: the buffer is a valid out-parameter.
    let length = unsafe { GetDlgItemTextW(dialog, id, &mut buffer) } as usize;
    wide_to_string(&buffer[..length])
}

/// Sets the check state of a checkbox.
unsafe fn set_check(dialog: HWND, id: i32, checked: bool) {
    let control = get_child(dialog, id);
    if control.is_invalid() {
        return;
    }
    // SAFETY: the control is alive.
    unsafe {
        let _ = SendMessageW(
            control,
            BM_SETCHECK,
            Some(WPARAM(if checked { 1 } else { 0 })),
            Some(LPARAM(0)),
        );
    }
}

/// Reads the check state of a checkbox.
unsafe fn check_of(dialog: HWND, id: i32) -> bool {
    let control = get_child(dialog, id);
    if control.is_invalid() {
        return false;
    }
    // SAFETY: the control is alive.
    let result = unsafe { SendMessageW(control, BM_GETCHECK, None, Some(LPARAM(0))) };
    result.0 == 1
}

/// Centres the dialog on the screen.
unsafe fn center(dialog: HWND) {
    let mut rect = RECT::default();
    // SAFETY: the rectangle is a valid out-parameter.
    unsafe {
        let _ = GetWindowRect(dialog, &mut rect);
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
    // SAFETY: the dialog belongs to this thread.
    unsafe {
        let _ = SetWindowPos(
            dialog,
            None,
            (screen - width) / 2,
            (screen_height - height) / 2,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Turns a resource id into the pointer the resource functions expect.
///
/// This is what `MAKEINTRESOURCE` does in C: the id is passed in the
/// pointer itself, and the system recognises it as a resource id.
fn resource_id(id: u16) -> PCWSTR {
    PCWSTR::from_raw(id as usize as *const u16)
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
