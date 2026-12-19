//! The settings window, rendered entirely by GPUI.
//!
//! The layout mirrors the old Win32 dialog: the same rows, the same captions
//! and the same classic Windows controls (text fields, checkboxes, push
//! buttons and the 48-colour palette), drawn by GPUI instead of the common
//! controls library. The window still hands the accepted settings back over
//! a channel so that the app shell can re-register the hotkeys.

use crate::ui::color_picker::{colorref_to_gpui, format_hex, parse_hex, rgb_to_colorref, PALETTE};
use crate::ui::text_field::TextField;
use crate::win::registry::{
    color_name, format_hotkey, Settings, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
};
use gpui::TitlebarOptions;
use gpui::{
    div, px, rgb, size, white, App, AppContext, Bounds, ClickEvent, Context, CursorStyle, Div,
    ElementId, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, Keystroke, MouseButton,
    MouseDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    TaskExt, Window, WindowBounds, WindowOptions,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, KBDLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const WINDOW_BG: u32 = 0xF3F3F3;
const TEXT: u32 = 0x1F1F1F;
const MUTED: u32 = 0x606060;
const BORDER: u32 = 0xCCCCCC;
const ACCENT: u32 = 0x0067C0;
const BUTTON_BG: u32 = 0xFBFBFB;
const BUTTON_HOVER: u32 = 0xF0F0F0;
const BUTTON_ACTIVE: u32 = 0xE5E5E5;
const ERROR: u32 = 0xC42B1C;

/// Which of the two hotkeys is being recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotkeyTarget {
    Region,
    Active,
}

/// The modal layer currently shown over the settings form.
enum Overlay {
    Folder(FolderPicker),
    Color { error: Option<String> },
    Warning(String),
}

/// A small directory browser for the save root.
struct FolderPicker {
    current: PathBuf,
    dirs: Vec<PathBuf>,
}

impl FolderPicker {
    fn new(start: &str) -> Self {
        let mut current = PathBuf::from(start.trim());
        if current.as_os_str().is_empty() || !current.is_dir() {
            current = nearest_existing_directory(&current);
        }
        let mut picker = Self {
            current,
            dirs: Vec::new(),
        };
        picker.refresh();
        picker
    }

    fn refresh(&mut self) {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&self.current)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort_by_key(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        });
        self.dirs = dirs;
    }

    fn enter(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.current = path;
            self.refresh();
        }
    }

    fn up(&mut self) {
        if let Some(parent) = self.current.parent() {
            if parent != self.current && !parent.as_os_str().is_empty() {
                self.current = parent.to_path_buf();
                self.refresh();
            }
        }
    }

    fn display_path(&self) -> String {
        self.current.display().to_string()
    }
}

/// Finds the closest existing directory at or above `path`.
fn nearest_existing_directory(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    loop {
        if current.is_dir() {
            return current;
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    drives()
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from(r"C:\"))
}

/// The drives that exist on this machine.
fn drives() -> Vec<PathBuf> {
    (b'A'..=b'Z')
        .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
        .filter(|path| path.exists())
        .collect()
}

/// A character filter that allows any printable character.
fn any_text(ch: char) -> bool {
    !ch.is_control()
}

/// A character filter for the JPEG quality field.
fn digits_only(ch: char) -> bool {
    ch.is_ascii_digit()
}

/// A character filter for a hex colour value.
fn hex_chars_only(ch: char) -> bool {
    ch.is_ascii_hexdigit() || ch == '#'
}

/// The state of the settings window.
struct SettingsView {
    sender: Option<async_channel::Sender<Option<Settings>>>,
    original: Settings,
    root_focus: FocusHandle,
    save_root: TextField,
    quality: TextField,
    color_hex: TextField,
    mark_color: u32,
    region_hotkey: (u32, u32),
    active_hotkey: (u32, u32),
    use_process_folder: bool,
    elevate: bool,
    auto_copy_on_save: bool,
    exclude_frame: bool,
    play_sound: bool,
    recording: Option<HotkeyTarget>,
    /// Whether the global hotkeys were suspended for recording.
    hotkeys_suspended: bool,
    /// The low-level keyboard hook that captures Print Screen while recording.
    print_screen_hook: Option<HHOOK>,
    overlay: Option<Overlay>,
    first_frame: bool,
    focus_color_hex: bool,
}

impl Drop for SettingsView {
    fn drop(&mut self) {
        // Closing the window with the titlebar button while recording must
        // not leave the global hotkeys disabled or the hook installed.
        self.end_recording();
    }
}

impl SettingsView {
    fn new(
        settings: Settings,
        sender: async_channel::Sender<Option<Settings>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let root_focus = cx.focus_handle();
        let mut save_root = TextField::with_text(settings.save_root.clone(), cx);
        save_root.focus = cx.focus_handle().tab_index(1).tab_stop(true);
        let mut quality = TextField::with_text(settings.jpeg_quality.to_string(), cx);
        quality.focus = cx.focus_handle().tab_index(2).tab_stop(true);
        let mut color_hex = TextField::with_text(format_hex(settings.mark_color), cx);
        color_hex.focus = cx.focus_handle().tab_index(3).tab_stop(true);

        Self {
            sender: Some(sender),
            original: settings.clone(),
            root_focus,
            save_root,
            quality,
            color_hex,
            mark_color: settings.mark_color,
            region_hotkey: (settings.region_mods, settings.region_vk),
            active_hotkey: (settings.active_mods, settings.active_vk),
            use_process_folder: settings.use_process_folder,
            elevate: settings.elevate,
            auto_copy_on_save: settings.auto_copy_on_save,
            exclude_frame: settings.exclude_frame,
            play_sound: settings.play_sound,
            recording: None,
            hotkeys_suspended: false,
            print_screen_hook: None,
            overlay: None,
            first_frame: true,
            focus_color_hex: false,
        }
    }

    fn begin_recording(
        &mut self,
        target: HotkeyTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_recording = self.recording.is_some();
        self.recording = Some(target);
        if !was_recording {
            self.start_print_screen_capture(cx);
        }
        if !self.hotkeys_suspended {
            // The global hotkeys would take their own combinations away from
            // the window (and fire a capture), so they are released while
            // the user presses the new combination.
            crate::win::agent::suspend_hotkeys();
            self.hotkeys_suspended = true;
        }
        self.root_focus.focus(window, cx);
        cx.notify();
    }

    fn end_recording(&mut self) {
        self.recording = None;
        self.stop_print_screen_hook();
        self.resume_hotkeys();
    }

    fn resume_hotkeys(&mut self) {
        if self.hotkeys_suspended {
            self.hotkeys_suspended = false;
            crate::win::agent::resume_hotkeys();
        }
    }

    fn stop_print_screen_hook(&mut self) {
        if let Some(hook) = self.print_screen_hook.take() {
            // SAFETY: the hook was installed by this thread and is removed once.
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
    }

    fn start_print_screen_capture(&mut self, cx: &mut Context<Self>) {
        if self.print_screen_hook.is_none() {
            // SAFETY: the callback has the required ABI and only reads the
            // keyboard state; the hook is removed in stop_print_screen_hook.
            match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(print_screen_hook_proc), None, 0) } {
                Ok(hook) => self.print_screen_hook = Some(hook),
                Err(error) => {
                    eprintln!("[snapall] warning: the Print Screen hook failed: {error}");
                }
            }
        }

        let mut seen_seq = PRINT_SCREEN_SEQ.load(Ordering::SeqCst);
        let mut was_down = print_screen_down();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
                let keep_watching = this.update(cx, |this, cx| {
                    if this.recording.is_none() {
                        return false;
                    }

                    let seq = PRINT_SCREEN_SEQ.load(Ordering::SeqCst);
                    let captured = seq != seen_seq;
                    if captured {
                        seen_seq = seq;
                    }
                    let down = print_screen_down();
                    let pressed = down && !was_down;
                    was_down = down;

                    if captured || pressed {
                        let (mods, vk) = if captured {
                            let packed = PRINT_SCREEN_CAPTURE.load(Ordering::SeqCst);
                            ((packed >> 32) as u32, packed as u32)
                        } else {
                            (async_modifiers(), 0x2C)
                        };
                        this.record_hotkey(mods, vk, cx);
                        return false;
                    }
                    true
                });
                match keep_watching {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    fn record_hotkey(&mut self, mods: u32, vk: u32, cx: &mut Context<Self>) {
        let Some(target) = self.recording else {
            return;
        };
        match target {
            HotkeyTarget::Region => self.region_hotkey = (mods, vk),
            HotkeyTarget::Active => self.active_hotkey = (mods, vk),
        }
        self.end_recording();
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();

        // Recording a hotkey takes every key.
        if self.recording.is_some() {
            // Keep the key away from the system window procedure: otherwise
            // Alt and F10 open the window menu and Enter/Escape act twice.
            cx.stop_propagation();
            if key == "escape" {
                self.end_recording();
                cx.notify();
                return;
            }
            if matches!(key, "enter" | "space" | "tab" | "capslock") {
                return;
            }
            if let Some((mods, vk)) = hotkey_from_keystroke(keystroke) {
                self.record_hotkey(mods, vk, cx);
            }
            return;
        }

        // A modal layer owns the keyboard while it is open.
        if self.overlay.is_some() {
            if key == "escape" {
                self.close_overlay(window, cx);
                return;
            }
            if key == "enter" {
                match self.overlay {
                    Some(Overlay::Warning(_)) => self.close_overlay(window, cx),
                    Some(Overlay::Folder(_)) => self.pick_current_folder(window, cx),
                    Some(Overlay::Color { .. }) => self.confirm_color(window, cx),
                    None => {}
                }
                return;
            }
            if matches!(self.overlay, Some(Overlay::Color { .. }))
                && self.color_hex.focus.is_focused(window)
            {
                self.color_hex.handle_key(keystroke, cx, hex_chars_only, 7);
                if let Some(Overlay::Color { error }) = &mut self.overlay {
                    *error = None;
                }
                cx.notify();
            }
            return;
        }

        if key == "escape" {
            self.cancel(window, cx);
            return;
        }
        if key == "enter" {
            self.apply(window, cx);
            return;
        }
        if key == "tab" {
            if keystroke.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            return;
        }

        if self.save_root.focus.is_focused(window) {
            self.save_root.handle_key(keystroke, cx, any_text, 512);
            cx.notify();
            return;
        }
        if self.quality.focus.is_focused(window) {
            self.quality.handle_key(keystroke, cx, digits_only, 3);
            cx.notify();
        }
    }

    fn restore_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let defaults = Settings::default();
        self.save_root.set_text(defaults.save_root);
        self.quality.set_text(defaults.jpeg_quality.to_string());
        self.mark_color = defaults.mark_color;
        self.color_hex.set_text(format_hex(defaults.mark_color));
        self.region_hotkey = (defaults.region_mods, defaults.region_vk);
        self.active_hotkey = (defaults.active_mods, defaults.active_vk);
        self.use_process_folder = defaults.use_process_folder;
        self.elevate = defaults.elevate;
        self.auto_copy_on_save = defaults.auto_copy_on_save;
        self.exclude_frame = defaults.exclude_frame;
        self.play_sound = defaults.play_sound;
        self.end_recording();
        self.overlay = None;
        self.root_focus.focus(window, cx);
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut settings = self.original.clone();

        let root = self.save_root.text.trim();
        if !root.is_empty() {
            settings.save_root = root.to_string();
        }
        if let Ok(quality) = self.quality.text.trim().parse::<i64>() {
            settings.jpeg_quality = quality.clamp(1, 100) as u8;
        }

        settings.mark_color = self.mark_color;
        settings.use_process_folder = self.use_process_folder;
        settings.elevate = self.elevate;
        settings.auto_copy_on_save = self.auto_copy_on_save;
        settings.exclude_frame = self.exclude_frame;
        settings.play_sound = self.play_sound;
        settings.region_mods = self.region_hotkey.0;
        settings.region_vk = self.region_hotkey.1;
        settings.active_mods = self.active_hotkey.0;
        settings.active_vk = self.active_hotkey.1;

        if settings.region_vk != 0
            && settings.region_vk == settings.active_vk
            && settings.region_mods == settings.active_mods
        {
            self.overlay = Some(Overlay::Warning("两个快捷键不能相同。".to_string()));
            self.root_focus.focus(window, cx);
            cx.notify();
            return;
        }

        if let Err(error) = settings.save() {
            eprintln!("[snapall] warning: the settings could not be saved: {error}");
        }

        self.end_recording();
        if let Some(sender) = self.sender.take() {
            let _ = sender.try_send(Some(settings));
        }
        window.remove_window();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = cx;
        self.end_recording();
        if let Some(sender) = self.sender.take() {
            let _ = sender.try_send(None);
        }
        window.remove_window();
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.root_focus.focus(window, cx);
        cx.notify();
    }

    fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = FolderPicker::new(&self.save_root.text);
        self.overlay = Some(Overlay::Folder(picker));
        self.root_focus.focus(window, cx);
        cx.notify();
    }

    fn open_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.color_hex.set_text(format_hex(self.mark_color));
        self.overlay = Some(Overlay::Color { error: None });
        self.focus_color_hex = true;
        let _ = window;
        cx.notify();
    }

    fn confirm_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match parse_hex(&self.color_hex.text) {
            Some(color) => {
                self.mark_color = color;
                self.overlay = None;
                self.root_focus.focus(window, cx);
                cx.notify();
            }
            None => {
                if let Some(Overlay::Color { error }) = &mut self.overlay {
                    *error = Some("请输入有效的颜色值，例如 #RRGGBB。".to_string());
                }
                cx.notify();
            }
        }
    }

    fn pick_color_swatch(&mut self, rgb_value: u32, cx: &mut Context<Self>) {
        self.mark_color = rgb_to_colorref(rgb_value);
        self.color_hex.set_text(format_hex(self.mark_color));
        if let Some(Overlay::Color { error }) = &mut self.overlay {
            *error = None;
        }
        cx.notify();
    }

    fn pick_current_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Overlay::Folder(picker)) = &self.overlay {
            let path = picker.display_path();
            self.save_root.set_text(path);
        }
        self.overlay = None;
        self.root_focus.focus(window, cx);
        cx.notify();
    }

    fn enter_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(Overlay::Folder(picker)) = &mut self.overlay {
            picker.enter(path);
        }
        cx.notify();
    }

    fn folder_up(&mut self, cx: &mut Context<Self>) {
        if let Some(Overlay::Folder(picker)) = &mut self.overlay {
            picker.up();
        }
        cx.notify();
    }

    fn folder_drive(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(Overlay::Folder(picker)) = &mut self.overlay {
            picker.enter(path);
        }
        cx.notify();
    }

    fn pick_swatch(&mut self, window: &mut Window, rgb_value: u32, cx: &mut Context<Self>) {
        self.pick_color_swatch(rgb_value, cx);
        self.color_hex.focus.focus(window, cx);
    }

    fn render_overlay(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = div()
            .id("settings-overlay")
            .occlude()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x00000055));

        match &self.overlay {
            Some(Overlay::Warning(message)) => overlay.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .w(px(320.0))
                    .p(px(18.0))
                    .bg(rgb(WINDOW_BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded(px(6.0))
                    .shadow_lg()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_size(px(20.0))
                                    .text_color(rgb(0xCA5010))
                                    .child("!"),
                            )
                            .child(SharedString::from(message.clone())),
                    )
                    .child(div().flex().justify_end().child(dialog_button(
                        "warning-ok",
                        "确定",
                        78.0,
                        true,
                        cx.listener(|this, _event, window, cx| {
                            this.close_overlay(window, cx);
                        }),
                    ))),
            ),
            Some(Overlay::Folder(picker)) => {
                let current = picker.display_path();
                let dirs = picker.dirs.clone();
                let drive_paths = drives();
                let list = dirs.iter().map(|path| {
                    let path = path.clone();
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    div()
                        .id(SharedString::from(format!("folder-{}", path.display())))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .h(px(26.0))
                        .px(px(6.0))
                        .rounded(px(3.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(0xE5F1FB)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.enter_folder(path.clone(), cx);
                        }))
                        .child(div().text_color(rgb(0xD4A017)).child("▸"))
                        .child(SharedString::from(name))
                        .into_any_element()
                });

                overlay.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .w(px(470.0))
                        .h(px(390.0))
                        .p(px(18.0))
                        .bg(rgb(WINDOW_BG))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .rounded(px(6.0))
                        .shadow_lg()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child("选择文件夹")
                                .child(div().flex_1())
                                .child(dialog_button(
                                    "folder-up",
                                    "上一级",
                                    72.0,
                                    false,
                                    cx.listener(|this, _event, _window, cx| {
                                        this.folder_up(cx);
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .h(px(28.0))
                                .px(px(8.0))
                                .bg(white())
                                .border_1()
                                .border_color(rgb(BORDER))
                                .rounded(px(3.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(SharedString::from(current)),
                        )
                        .child(div().flex().flex_row().flex_wrap().gap(px(4.0)).children(
                            drive_paths.into_iter().map(|drive| {
                                let label = drive.display().to_string();
                                let path = drive.clone();
                                dialog_button(
                                    SharedString::from(format!("folder-drive-{}", drive.display())),
                                    label,
                                    48.0,
                                    false,
                                    cx.listener(move |this, _event, _window, cx| {
                                        this.folder_drive(path.clone(), cx);
                                    }),
                                )
                                .into_any_element()
                            }),
                        ))
                        .child(
                            div()
                                .id("folder-list")
                                .flex()
                                .flex_col()
                                .flex_1()
                                .overflow_y_scroll()
                                .border_1()
                                .border_color(rgb(BORDER))
                                .bg(white())
                                .p(px(4.0))
                                .children(list),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .gap(px(8.0))
                                .child(dialog_button(
                                    "folder-select",
                                    "选择此文件夹",
                                    112.0,
                                    true,
                                    cx.listener(|this, _event, window, cx| {
                                        this.pick_current_folder(window, cx);
                                    }),
                                ))
                                .child(dialog_button(
                                    "folder-cancel",
                                    "取消",
                                    78.0,
                                    false,
                                    cx.listener(|this, _event, window, cx| {
                                        this.close_overlay(window, cx);
                                    }),
                                )),
                        ),
                )
            }
            Some(Overlay::Color { error }) => {
                let hex_focused = self.color_hex.focus.is_focused(window);
                let selected_rgb = crate::ui::color_picker::colorref_to_rgb(self.mark_color);
                let swatches = PALETTE.iter().enumerate().map(|(index, value)| {
                    let value = *value;
                    let selected = selected_rgb == value;
                    div()
                        .id(SharedString::from(format!("settings-swatch-{index}")))
                        .w(px(35.5))
                        .h(px(24.0))
                        .rounded(px(2.0))
                        .border_1()
                        .border_color(if selected { rgb(ACCENT) } else { rgb(0x9A9A9A) })
                        .bg(rgb(value))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.pick_swatch(window, value, cx);
                        }))
                        .into_any_element()
                });

                overlay.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .w(px(352.0))
                        .p(px(18.0))
                        .bg(rgb(WINDOW_BG))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .rounded(px(6.0))
                        .shadow_lg()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .w(px(64.0))
                                        .h(px(34.0))
                                        .rounded(px(3.0))
                                        .border_1()
                                        .border_color(rgb(0x7A7A7A))
                                        .bg(colorref_to_gpui(self.mark_color)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child("当前颜色")
                                        .child(div().text_color(rgb(MUTED)).child(
                                            SharedString::from(format_hex(self.mark_color)),
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(4.0))
                                .w(px(316.0))
                                .children(swatches),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(div().w(px(72.0)).child("颜色值："))
                                .child(
                                    div()
                                        .id("settings-color-hex")
                                        .track_focus(&self.color_hex.focus)
                                        .flex()
                                        .items_center()
                                        .flex_1()
                                        .h(px(26.0))
                                        .px(px(7.0))
                                        .bg(white())
                                        .border_1()
                                        .border_color(if hex_focused {
                                            rgb(ACCENT)
                                        } else {
                                            rgb(BORDER)
                                        })
                                        .rounded(px(3.0))
                                        .cursor(CursorStyle::IBeam)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _event, window, cx| {
                                                this.color_hex.focus.focus(window, cx);
                                                cx.notify();
                                            }),
                                        )
                                        .child(SharedString::from(self.color_hex.text.clone())),
                                ),
                        )
                        .child(
                            div()
                                .h(px(18.0))
                                .text_color(rgb(ERROR))
                                .child(SharedString::from(error.clone().unwrap_or_default())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .gap(px(8.0))
                                .child(dialog_button(
                                    "color-ok",
                                    "确定",
                                    78.0,
                                    true,
                                    cx.listener(|this, _event, window, cx| {
                                        this.confirm_color(window, cx);
                                    }),
                                ))
                                .child(dialog_button(
                                    "color-cancel",
                                    "取消",
                                    78.0,
                                    false,
                                    cx.listener(|this, _event, window, cx| {
                                        this.close_overlay(window, cx);
                                    }),
                                )),
                        ),
                )
            }
            None => overlay,
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.first_frame {
            self.first_frame = false;
            self.root_focus.focus(window, cx);
        }
        if self.focus_color_hex {
            self.focus_color_hex = false;
            if matches!(self.overlay, Some(Overlay::Color { .. })) {
                self.color_hex.focus.focus(window, cx);
            }
        }

        let save_focused = self.save_root.focus.is_focused(window);
        let quality_focused = self.quality.focus.is_focused(window);

        let mut root = div()
            .id("snapall-settings")
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(|this, _event, _window, cx| {
                if this.recording.is_some() {
                    cx.stop_propagation();
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(18.0))
            .bg(rgb(WINDOW_BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.0))
            .font_family("Microsoft YaHei UI")
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(label("保存目录："))
                    .child(text_box(
                        "save-root",
                        &self.save_root,
                        save_focused,
                        cx.listener(|this, _event, window, cx| {
                            this.save_root.focus.focus(window, cx);
                            cx.notify();
                        }),
                    ))
                    .child(dialog_button(
                        "browse",
                        "浏览...",
                        72.0,
                        false,
                        cx.listener(|this, _event, window, cx| {
                            this.open_folder(window, cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(label("JPEG 质量："))
                    .child(div().w(px(76.0)).flex().child(text_box(
                        "quality",
                        &self.quality,
                        quality_focused,
                        cx.listener(|this, _event, window, cx| {
                            this.quality.focus.focus(window, cx);
                            cx.notify();
                        }),
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(label("标注颜色："))
                    .child(
                        div()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(2.0))
                            .border_1()
                            .border_color(rgb(0x7A7A7A))
                            .bg(colorref_to_gpui(self.mark_color)),
                    )
                    .child(dialog_button(
                        "mark-color",
                        format!("选择颜色...（{}）", color_name(self.mark_color)),
                        186.0,
                        false,
                        cx.listener(|this, _event, window, cx| {
                            this.open_color(window, cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(label("区域截图快捷键："))
                    .child(hotkey_button(
                        "region-hotkey",
                        &format_hotkey(self.region_hotkey),
                        self.recording == Some(HotkeyTarget::Region),
                        cx.listener(|this, _event, window, cx| {
                            this.begin_recording(HotkeyTarget::Region, window, cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(label("活动窗口快捷键："))
                    .child(hotkey_button(
                        "active-hotkey",
                        &format_hotkey(self.active_hotkey),
                        self.recording == Some(HotkeyTarget::Active),
                        cx.listener(|this, _event, window, cx| {
                            this.begin_recording(HotkeyTarget::Active, window, cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .mt(px(2.0))
                    .child(check_row(
                        "use-process-folder",
                        "按进程名分文件夹",
                        self.use_process_folder,
                        cx.listener(|this, _event, _window, cx| {
                            this.use_process_folder = !this.use_process_folder;
                            cx.notify();
                        }),
                    ))
                    .child(check_row(
                        "elevate",
                        "以管理员身份启动",
                        self.elevate,
                        cx.listener(|this, _event, _window, cx| {
                            this.elevate = !this.elevate;
                            cx.notify();
                        }),
                    ))
                    .child(check_row(
                        "auto-copy",
                        "保存后同时复制到剪贴板",
                        self.auto_copy_on_save,
                        cx.listener(|this, _event, _window, cx| {
                            this.auto_copy_on_save = !this.auto_copy_on_save;
                            cx.notify();
                        }),
                    ))
                    .child(check_row(
                        "exclude-frame",
                        "截图不含标题栏和边框",
                        self.exclude_frame,
                        cx.listener(|this, _event, _window, cx| {
                            this.exclude_frame = !this.exclude_frame;
                            cx.notify();
                        }),
                    ))
                    .child(check_row(
                        "play-sound",
                        "截图后播放声音",
                        self.play_sound,
                        cx.listener(|this, _event, _window, cx| {
                            this.play_sound = !this.play_sound;
                            cx.notify();
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .mt(px(4.0))
                    .child(dialog_button(
                        "defaults",
                        "恢复默认",
                        96.0,
                        false,
                        cx.listener(|this, _event, window, cx| {
                            this.restore_defaults(window, cx);
                        }),
                    ))
                    .child(div().flex_1())
                    .child(dialog_button(
                        "ok",
                        "确定",
                        82.0,
                        true,
                        cx.listener(|this, _event, window, cx| {
                            this.apply(window, cx);
                        }),
                    ))
                    .child(dialog_button(
                        "cancel",
                        "取消",
                        82.0,
                        false,
                        cx.listener(|this, _event, window, cx| {
                            this.cancel(window, cx);
                        }),
                    )),
            );

        if self.overlay.is_some() {
            root = root.child(self.render_overlay(window, cx));
        }

        root
    }
}

/// Opens the settings window.
///
/// The new settings are sent over the returned channel when the window is
/// closed; `None` means that the user cancelled it. The caller is not
/// blocked while the window is open.
pub fn open(cx: &mut App) -> async_channel::Receiver<Option<Settings>> {
    let (sender, receiver) = async_channel::bounded(1);
    let settings = Settings::load();
    let bounds = Bounds::centered(None, size(px(620.0), px(432.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("设置".into()),
            ..Default::default()
        }),
        is_resizable: false,
        ..Default::default()
    };

    cx.open_window(options, move |_window, cx| {
        cx.new(|cx| SettingsView::new(settings, sender, cx))
    })
    .detach_and_log_err(cx);

    receiver
}

fn label(text: &'static str) -> Div {
    div().w(px(128.0)).flex_shrink_0().child(text)
}

/// A single-line text box with the classic Windows look.
fn text_box(
    id: impl Into<ElementId>,
    field: &TextField,
    focused: bool,
    listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let text = if field.selected && !field.text.is_empty() {
        div()
            .bg(rgb(ACCENT))
            .text_color(white())
            .child(SharedString::from(field.text.clone()))
            .into_any_element()
    } else {
        div()
            .child(SharedString::from(field.text.clone()))
            .into_any_element()
    };

    div()
        .id(id)
        .track_focus(&field.focus)
        .flex()
        .items_center()
        .flex_1()
        .h(px(26.0))
        .px(px(7.0))
        .bg(white())
        .border_1()
        .border_color(if focused { rgb(ACCENT) } else { rgb(BORDER) })
        .rounded(px(3.0))
        .cursor(CursorStyle::IBeam)
        .overflow_hidden()
        .whitespace_nowrap()
        .on_mouse_down(MouseButton::Left, listener)
        .child(text)
}

/// A classic Windows push button.
fn dialog_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    width: f32,
    primary: bool,
    listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(28.0))
        .w(px(width))
        .flex_shrink_0()
        .border_1()
        .border_color(if primary { rgb(ACCENT) } else { rgb(BORDER) })
        .rounded(px(4.0))
        .bg(rgb(BUTTON_BG))
        .text_size(px(13.0))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(BUTTON_HOVER)))
        .active(|style| style.bg(rgb(BUTTON_ACTIVE)))
        .on_click(listener)
        .child(label.into())
}

/// A hotkey field. It is a button that shows the combination or the prompt
/// while it is waiting for the key press.
fn hotkey_button(
    id: impl Into<ElementId>,
    caption: &str,
    recording: bool,
    listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(28.0))
        .w(px(286.0))
        .px(px(10.0))
        .border_1()
        .border_color(if recording { rgb(ACCENT) } else { rgb(BORDER) })
        .rounded(px(4.0))
        .bg(rgb(BUTTON_BG))
        .text_size(px(13.0))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(BUTTON_HOVER)))
        .active(|style| style.bg(rgb(BUTTON_ACTIVE)))
        .on_click(listener)
        .child(SharedString::from(if recording {
            "按下快捷键...".to_string()
        } else {
            caption.to_string()
        }))
}

/// A checkbox with its label; the whole row is clickable.
fn check_row(
    id: impl Into<ElementId>,
    text: &'static str,
    checked: bool,
    listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .h(px(24.0))
        .cursor_pointer()
        .rounded(px(2.0))
        .hover(|style| style.bg(rgb(0xE9E9E9)))
        .on_click(listener)
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(14.0))
                .h(px(14.0))
                .rounded(px(2.0))
                .border_1()
                .border_color(if checked { rgb(ACCENT) } else { rgb(0x8A8A8A) })
                .bg(if checked {
                    gpui::rgb(ACCENT)
                } else {
                    gpui::rgb(0xFFFFFF)
                })
                .text_color(white())
                .text_size(px(10.0))
                .child(if checked { "✓" } else { "" }),
        )
        .child(text)
}

/// Maps a GPUI keystroke onto the Win32 registration pair `(mods, vk)`.
fn hotkey_from_keystroke(keystroke: &Keystroke) -> Option<(u32, u32)> {
    let mut mods = 0;
    if keystroke.modifiers.control {
        mods |= MOD_CONTROL;
    }
    if keystroke.modifiers.alt {
        mods |= MOD_ALT;
    }
    if keystroke.modifiers.shift || shift_is_down() {
        // GPUI turns Shift+digit/OEM into the shifted symbol and clears the
        // Shift flag again; the Win32 registration still needs the modifier.
        mods |= MOD_SHIFT;
    }
    if keystroke.modifiers.platform {
        mods |= MOD_WIN;
    }

    let vk = virtual_key(&keystroke.key, keystroke.key_char.as_deref())?;
    Some((mods, vk))
}

/// Whether a Shift key is held down right now.
fn shift_is_down() -> bool {
    // SAFETY: GetKeyState only reads the keyboard state.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x10) < 0 }
}

/// The latest Print Screen capture sealed by the keyboard hook.
static PRINT_SCREEN_CAPTURE: AtomicU64 = AtomicU64::new(0);
/// Counter bumped on every Print Screen keydown seen by the hook.
static PRINT_SCREEN_SEQ: AtomicU32 = AtomicU32::new(0);

/// Whether Print Screen is physically down right now.
fn print_screen_down() -> bool {
    // SAFETY: GetAsyncKeyState only reads keyboard state.
    unsafe { GetAsyncKeyState(0x2C) < 0 }
}

/// The modifiers held right now, from the asynchronous key state.
fn async_modifiers() -> u32 {
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) < 0 };
    let mut mods = 0;
    if down(0x11) {
        mods |= MOD_CONTROL;
    }
    if down(0x12) {
        mods |= MOD_ALT;
    }
    if down(0x10) {
        mods |= MOD_SHIFT;
    }
    if down(0x5B) || down(0x5C) {
        mods |= MOD_WIN;
    }
    mods
}

/// Captures Print Screen while the settings window records a shortcut.
///
/// A global hotkey registered by another process (or by Windows itself) takes
/// the key before the window sees a `WM_KEYDOWN`. The low-level hook runs
/// before that dispatch: it records the key and swallows it, so the other
/// application does not act on it either.
unsafe extern "system" fn print_screen_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        // SAFETY: for HC_ACTION the system passes a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.vkCode == 0x2C {
            let message = wparam.0 as u32;
            if message == WM_KEYDOWN || message == WM_SYSKEYDOWN {
                let mods = async_modifiers();
                PRINT_SCREEN_CAPTURE
                    .store(((mods as u64) << 32) | 0x2C, Ordering::SeqCst);
                PRINT_SCREEN_SEQ.fetch_add(1, Ordering::SeqCst);
            }
            if message == WM_KEYDOWN
                || message == WM_KEYUP
                || message == WM_SYSKEYDOWN
                || message == WM_SYSKEYUP
            {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: forwarding the event to the next hook is always valid.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// The Win32 virtual-key code of a GPUI key name.
fn virtual_key(key: &str, key_char: Option<&str>) -> Option<u32> {
    let lower = key.to_ascii_lowercase();
    match lower.as_str() {
        "space" => return Some(0x20),
        "enter" => return Some(0x0D),
        "tab" => return Some(0x09),
        "escape" => return Some(0x1B),
        "backspace" => return Some(0x08),
        "delete" => return Some(0x2E),
        "insert" => return Some(0x2D),
        "home" => return Some(0x24),
        "end" => return Some(0x23),
        "pageup" => return Some(0x21),
        "pagedown" => return Some(0x22),
        "left" => return Some(0x25),
        "up" => return Some(0x26),
        "right" => return Some(0x27),
        "down" => return Some(0x28),
        "printscreen" | "print" | "snapshot" => return Some(0x2C),
        "pause" | "break" => return Some(0x13),
        "scrolllock" | "scroll" => return Some(0x91),
        "numlock" => return Some(0x90),
        "menu" | "contextmenu" => return Some(0x5D),
        _ => {}
    }
    if let Some(number) = lower.strip_prefix('f') {
        if let Ok(number) = number.parse::<u32>() {
            if (1..=24).contains(&number) {
                return Some(0x70 + number - 1);
            }
        }
    }
    if lower.chars().count() == 1 {
        if let Some(vk) = single_char_vk(lower.chars().next().unwrap()) {
            return Some(vk);
        }
    }
    let character = key_char.and_then(|text| text.chars().next())?;
    single_char_vk(character.to_ascii_lowercase())
}

fn single_char_vk(ch: char) -> Option<u32> {
    if ch.is_ascii_lowercase() {
        return Some(ch.to_ascii_uppercase() as u32);
    }
    if ch.is_ascii_digit() {
        return Some(ch as u32);
    }
    match ch {
        '!' => Some(0x31),
        '@' => Some(0x32),
        '#' => Some(0x33),
        '$' => Some(0x34),
        '%' => Some(0x35),
        '^' => Some(0x36),
        '&' => Some(0x37),
        '*' => Some(0x38),
        '(' => Some(0x39),
        ')' => Some(0x30),
        '-' | '_' => Some(0xBD),
        '=' | '+' => Some(0xBB),
        '[' | '{' => Some(0xDB),
        ']' | '}' => Some(0xDD),
        '\\' | '|' => Some(0xDC),
        ';' | ':' => Some(0xBA),
        '\'' | '"' => Some(0xDE),
        ',' | '<' => Some(0xBC),
        '.' | '>' => Some(0xBE),
        '/' | '?' => Some(0xBF),
        '`' | '~' => Some(0xC0),
        _ => None,
    }
}
