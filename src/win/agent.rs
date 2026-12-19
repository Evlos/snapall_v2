//! The background agent: a dedicated Win32 thread that owns the tray icon and
//! the global hotkeys, and reports user actions back to the app.

use anyhow::{anyhow, Context, Result};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc as std_mpsc, Mutex};
use std::thread::JoinHandle;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallWindowProcW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW,
    LoadImageW, PostMessageW, PostQuitMessage, PostThreadMessageW, SetForegroundWindow, SetTimer,
    TrackPopupMenu, TranslateMessage, HICON, IMAGE_ICON, LR_DEFAULTSIZE, MF_SEPARATOR, MF_STRING,
    MSG, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY,
    WM_LBUTTONDBLCLK, WM_NULL, WM_QUIT, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_OVERLAPPED,
};

use crate::win::registry::Settings;

/// Class name of the hidden window that owns the tray icon.
const WINDOW_CLASS: &str = "SnapAllV2AgentWindow";
/// Title of the hidden window.
const WINDOW_TITLE: &str = "SnapAll";
/// Identifier of the tray icon.
const TRAY_ICON_ID: u32 = 1;
/// Message the shell sends to the tray icon owner.
const TRAY_CALLBACK_MESSAGE: u32 = WM_APP + 1;
/// Message that asks the agent to re-register the global hotkeys.
const WM_RELOAD_HOTKEYS: u32 = WM_APP + 2;
/// Message that asks the running instance to show a balloon.
const WM_SHOW_BALLOON: u32 = WM_APP + 3;
/// Message that asks the app to quit.
const WM_QUIT_APP: u32 = WM_APP + 4;
/// Message that asks the agent to release the global hotkeys.
const WM_SUSPEND_HOTKEYS: u32 = WM_APP + 5;
/// Message that asks the agent to register the global hotkeys again.
const WM_RESUME_HOTKEYS: u32 = WM_APP + 6;
/// Timer that samples the foreground window.
const TIMER_SAMPLE: usize = 1;
/// How often the foreground window is sampled, in milliseconds.
const SAMPLE_INTERVAL_MS: u32 = 400;
/// The longest text a balloon may have.
const BALLOON_TEXT_LIMIT: usize = 240;
/// Resource id of the embedded application icon.
const ICON_RESOURCE_ID: usize = 101;

const HOTKEY_REGION: i32 = 1;
const HOTKEY_ACTIVE_WINDOW: i32 = 2;

const MENU_REGION: usize = 1001;
const MENU_FULL: usize = 1002;
const MENU_SETTINGS: usize = 1003;
const MENU_EXIT: usize = 1004;
const MENU_ACTIVE_WINDOW: usize = 1005;

// The app is Chinese; keep its wording.
const LABEL_REGION: &str = "区域截图";
const LABEL_ACTIVE_WINDOW: &str = "活动窗口截图";
const LABEL_FULL: &str = "整屏截图";
const LABEL_SETTINGS: &str = "设置...";
const LABEL_EXIT: &str = "退出";

/// A user-visible action requested from the tray icon or a hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppCommand {
    /// Capture an arbitrary screen region.
    Region,
    /// Capture the currently active window.
    ActiveWindow,
    /// Capture the whole screen.
    FullScreen,
    /// Open the settings window.
    Settings,
    /// Quit the app.
    Quit,
}

/// The channel the agent reports user actions to.
static COMMANDS: Mutex<Option<async_channel::Sender<AppCommand>>> = Mutex::new(None);
/// Set once the agent has been asked to stop.
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Id of the agent thread, needed to wake its message loop.
static AGENT_THREAD_ID: AtomicU32 = AtomicU32::new(0);
/// Window handle of the agent, needed to deliver hotkey messages.
static AGENT_WINDOW: AtomicIsize = AtomicIsize::new(0);

/// Handle to the running agent thread. Dropping it stops the thread.
pub struct AgentHandle {
    thread: Option<JoinHandle<()>>,
}

impl AgentHandle {
    /// Stops the agent thread and waits for it to finish.
    pub fn stop(&mut self) {
        request_stop();
        if let Some(thread) = self.thread.take() {
            if thread.thread().id() == std::thread::current().id() {
                // Never wait for ourselves; dropping the handle detaches it.
                drop(thread);
            } else {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for AgentHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts the agent thread. `commands` receives every user action.
pub fn spawn(commands: async_channel::Sender<AppCommand>) -> Result<AgentHandle> {
    let (ready_tx, ready_rx) = std_mpsc::channel::<Result<isize, String>>();

    {
        let mut slot = COMMANDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(commands);
    }

    let thread = std::thread::Builder::new()
        .name("snapall-agent".to_string())
        .spawn(move || run_agent(ready_tx))
        .context("could not start the agent thread")?;

    match ready_rx.recv() {
        Ok(Ok(_window)) => Ok(AgentHandle { thread: Some(thread) }),
        Ok(Err(message)) => {
            let _ = thread.join();
            Err(anyhow!(message))
        }
        Err(_) => {
            let _ = thread.join();
            Err(anyhow!("the agent thread stopped before it created its window"))
        }
    }
}

/// The body of the agent thread.
fn run_agent(ready: std_mpsc::Sender<Result<isize, String>>) {
    let title = wide(WINDOW_TITLE);

    // SAFETY: querying the handle of the running module has no preconditions.
    let module = match unsafe { GetModuleHandleW(PCWSTR::null()) } {
        Ok(module) => module,
        Err(error) => {
            let _ = ready.send(Err(format!("GetModuleHandleW failed: {error}")));
            return;
        }
    };
    let instance = HINSTANCE(module.0);

    // The class description is a valid, initialised structure; the helper
    // keeps the class name alive for the registration.
    let class = match crate::win::class::register(
        WINDOW_CLASS,
        WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            ..Default::default()
        },
    ) {
        Ok(class) => class,
        Err(error) => {
            let _ = ready.send(Err(format!("{error}")));
            return;
        }
    };

    // SAFETY: the window is created with a registered class and a valid
    // instance handle; the hidden window only exists to own the tray icon.
    let window = match unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.name(),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    } {
        Ok(window) => window,
        Err(error) => {
            let _ = ready.send(Err(format!("CreateWindowExW failed: {error}")));
            // The class was registered above.
            crate::win::class::unregister(WINDOW_CLASS, instance);
            return;
        }
    };

    // SAFETY: the agent thread owns the message queue from here on.
    AGENT_THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    AGENT_WINDOW.store(window.0 as isize, Ordering::SeqCst);
    let _ = ready.send(Ok(window.0 as isize));

    let icon = load_tray_icon(instance);
    let tray = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: TRAY_ICON_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: TRAY_CALLBACK_MESSAGE,
        hIcon: icon,
        szTip: tip_buffer(WINDOW_TITLE),
        ..Default::default()
    };
    // SAFETY: the notification data is fully initialised.
    let tray_added = unsafe { Shell_NotifyIconW(NIM_ADD, &tray) }.as_bool();
    if !tray_added {
        eprintln!("[snapall] warning: the tray icon could not be added");
    }

    register_hotkeys(window);

    // The foreground window is sampled, so that an active-window capture has
    // a window to take even when the hotkey fired while one of our own
    // windows was in front.
    // SAFETY: the window belongs to this thread and is alive.
    let _ = unsafe { SetTimer(Some(window), TIMER_SAMPLE, SAMPLE_INTERVAL_MS, None) };

    loop {
        let mut message = MSG::default();
        // SAFETY: the message structure is a valid out-parameter.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            // 0 means WM_QUIT, negative means an error.
            break;
        }
        // SAFETY: the message came from the queue.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            break;
        }
    }

    AGENT_WINDOW.store(0, Ordering::SeqCst);
    if tray_added {
        // SAFETY: the notification data is still valid and the icon is ours.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &tray) };
    }
    // SAFETY: the window was created by this thread.
    let _ = unsafe { DestroyWindow(window) };
    // The class was registered by this thread.
    crate::win::class::unregister(WINDOW_CLASS, instance);
    if !icon.is_invalid() {
        // SAFETY: the icon was loaded by this thread and is not in use anymore.
        let _ = unsafe { DestroyIcon(icon) };
    }

    COMMANDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
}

/// The window procedure of the hidden agent window.
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_HOTKEY => {
            eprintln!("[snapall] hotkey {}", wparam.0);
            match wparam.0 as i32 {
                HOTKEY_REGION => send_command(AppCommand::Region),
                HOTKEY_ACTIVE_WINDOW => send_command(AppCommand::ActiveWindow),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if let Some(command) = menu_command(wparam.0 & 0xFFFF) {
                send_command(command);
            }
            LRESULT(0)
        }
        WM_RELOAD_HOTKEYS => {
            // The settings were changed; take the new hotkeys and register
            // them, replacing the old ones.
            let settings = PENDING_HOTKEYS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(settings) = settings {
                unregister_hotkeys(window);
                register_hotkeys_with(window, &settings);
            }
            LRESULT(0)
        }
        WM_SUSPEND_HOTKEYS => {
            // The settings window is recording a shortcut: release the
            // global hotkeys so the key reaches the window instead.
            unregister_hotkeys(window);
            LRESULT(0)
        }
        WM_RESUME_HOTKEYS => {
            unregister_hotkeys(window);
            let settings = Settings::load();
            register_hotkeys_with(window, &settings);
            LRESULT(0)
        }
        TRAY_CALLBACK_MESSAGE => {
            match lparam.0 as u32 & 0xFFFF {
                WM_RBUTTONUP => show_tray_menu(window),
                WM_LBUTTONDBLCLK => send_command(AppCommand::Region),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_SAMPLE {
                // Remember the foreground window, so that a capture still has
                // one to take when the hotkey fired while one of our own
                // windows was in front.
                crate::win::window::sample_foreground_window();
            }
            LRESULT(0)
        }
        WM_QUIT_APP => {
            send_command(AppCommand::Quit);
            LRESULT(0)
        }
        WM_SHOW_BALLOON => {
            // Another instance of the app asks for a balloon, for example
            // because it is already running.
            let text = PENDING_BALLOON
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(text) = text {
                show_tray_balloon(window, &text);
            }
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
            unsafe { CallWindowProcW(Some(default_window_proc), window, message, wparam, lparam) }
        }
    }
}

/// The default window procedure, in the ABI the window manager expects.
unsafe extern "system" fn default_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the default window procedure handles every message.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// The entries of the tray menu: their command id and their text.
///
/// The text of the two hotkey entries shows the shortcut behind them, the
/// same way the app does it.
pub fn tray_menu_entries(config: &Settings) -> Vec<(usize, String)> {
    vec![
        (
            MENU_REGION,
            format!(
                "{LABEL_REGION}\t{}",
                crate::win::registry::format_hotkey((config.region_mods, config.region_vk))
            ),
        ),
        (
            MENU_ACTIVE_WINDOW,
            format!(
                "{LABEL_ACTIVE_WINDOW}\t{}",
                crate::win::registry::format_hotkey((config.active_mods, config.active_vk))
            ),
        ),
        (MENU_FULL, LABEL_FULL.to_string()),
        (MENU_SETTINGS, LABEL_SETTINGS.to_string()),
        (MENU_EXIT, LABEL_EXIT.to_string()),
    ]
}

/// Maps a tray menu id to the command it triggers.
fn menu_command(id: usize) -> Option<AppCommand> {
    match id {
        MENU_REGION => Some(AppCommand::Region),
        MENU_ACTIVE_WINDOW => Some(AppCommand::ActiveWindow),
        MENU_FULL => Some(AppCommand::FullScreen),
        MENU_SETTINGS => Some(AppCommand::Settings),
        MENU_EXIT => Some(AppCommand::Quit),
        _ => None,
    }
}

/// Forwards a command to the app. Never blocks.
fn send_command(command: AppCommand) {
    let sender = COMMANDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let Some(sender) = sender else {
        return;
    };
    if sender.try_send(command).is_err() {
        // The app dropped the receiver: it is shutting down.
        request_stop();
    }
}

/// Asks the agent thread to leave its message loop.
fn request_stop() {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
    let thread_id = AGENT_THREAD_ID.load(Ordering::SeqCst);
    if thread_id != 0 {
        // SAFETY: posting WM_QUIT to our own thread queue is safe.
        let _ = unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

/// Shows the tray context menu and dispatches the selected entry.
fn show_tray_menu(window: HWND) {
    // SAFETY: creating a popup menu has no preconditions.
    let menu = match unsafe { CreatePopupMenu() } {
        Ok(menu) => menu,
        Err(error) => {
            eprintln!("[snapall] warning: the tray menu could not be created: {error}");
            return;
        }
    };

    // The menu shows the hotkeys behind the entries, like the app.
    let config = Settings::load();
    let entries = tray_menu_entries(&config);
    let region = wide(&entries[0].1);
    let active_window = wide(&entries[1].1);
    let full = wide(&entries[2].1);
    let settings = wide(&entries[3].1);
    let exit = wide(&entries[4].1);

    // SAFETY: the menu handle is valid and the labels are NUL-terminated UTF-16
    // buffers that outlive the calls.
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING, MENU_REGION, PCWSTR(region.as_ptr()));
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_ACTIVE_WINDOW,
            PCWSTR(active_window.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_STRING, MENU_FULL, PCWSTR(full.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, PCWSTR(settings.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, PCWSTR(exit.as_ptr()));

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
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));

        if selected.0 != 0 {
            // The menu dispatches through WM_COMMAND, so there is a single
            // place that maps ids.
            let _ = PostMessageW(
                Some(window),
                WM_COMMAND,
                WPARAM(selected.0 as usize),
                LPARAM(0),
            );
        }
    }
}

/// The window handle of the agent, or `None` while it is not running.
fn agent_window() -> Option<HWND> {
    let raw = AGENT_WINDOW.load(Ordering::SeqCst);
    (raw != 0).then_some(HWND(raw as *mut _))
}

/// Re-registers the global hotkeys after the settings changed.
///
/// The hotkeys belong to the agent's window, so the work has to happen on the
/// agent's thread. This posts a message that asks the agent to do it.
pub fn reload_hotkeys(settings: &Settings) -> Result<()> {
    let window = agent_window().context("the agent thread is not running")?;

    // The settings are handed over through a static, because the window
    // message can only carry a pointer-sized value.
    {
        let mut slot = PENDING_HOTKEYS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(settings.clone());
    }

    // SAFETY: posting a message to the agent window is safe.
    let posted = unsafe { PostMessageW(Some(window), WM_RELOAD_HOTKEYS, WPARAM(0), LPARAM(0)) };
    if posted.is_err() {
        anyhow::bail!("the agent window did not accept the hotkey reload");
    }
    Ok(())
}

/// Releases the global hotkeys while the settings window records a shortcut.
///
/// The message is posted to the agent window; it unregisters both hotkeys so
/// that the key presses reach the settings window instead of firing a capture.
pub fn suspend_hotkeys() {
    let Some(window) = agent_window() else {
        return;
    };
    // SAFETY: posting a message to the agent window is safe.
    let _ = unsafe { PostMessageW(Some(window), WM_SUSPEND_HOTKEYS, WPARAM(0), LPARAM(0)) };
}

/// Registers the global hotkeys again after recording a shortcut.
pub fn resume_hotkeys() {
    let Some(window) = agent_window() else {
        return;
    };
    // SAFETY: posting a message to the agent window is safe.
    let _ = unsafe { PostMessageW(Some(window), WM_RESUME_HOTKEYS, WPARAM(0), LPARAM(0)) };
}

/// The hotkeys that the agent should register next.
static PENDING_HOTKEYS: Mutex<Option<Settings>> = Mutex::new(None);

/// The text of the balloon the running instance should show.
static PENDING_BALLOON: Mutex<Option<String>> = Mutex::new(None);

/// Asks the running instance to quit.
///
/// The self test uses this to end the overlay mode.
pub fn quit() {
    let class = wide(WINDOW_CLASS);
    // SAFETY: the class name is a NUL-terminated UTF-16 buffer that outlives
    // the call.
    let Ok(window) = (unsafe { FindWindowW(PCWSTR(class.as_ptr()), None) }) else {
        return;
    };
    // SAFETY: posting a message to the agent window of the running instance
    // is safe.
    let _ = unsafe { PostMessageW(Some(window), WM_QUIT_APP, WPARAM(0), LPARAM(0)) };
}

/// Shows a balloon on the tray icon of the running instance.
///
/// The app is a tray app without a window, so the balloon is the only way to
/// tell the user something. A second instance uses this to say that the app is
/// already running.
pub fn notify(text: &str) {
    let class = wide(WINDOW_CLASS);
    // SAFETY: the class name is a NUL-terminated UTF-16 buffer that outlives
    // the call.
    let window = match unsafe { FindWindowW(PCWSTR(class.as_ptr()), None) } {
        Ok(window) => window,
        Err(_) => {
            // No instance is running, so there is no tray icon to show the
            // balloon on.
            return;
        }
    };

    {
        let mut slot = PENDING_BALLOON
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(text.to_string());
    }

    // SAFETY: posting a message to the agent window of the running instance
    // is safe.
    let _ = unsafe { PostMessageW(Some(window), WM_SHOW_BALLOON, WPARAM(0), LPARAM(0)) };
}

/// Shows a balloon on the tray icon.
fn show_tray_balloon(window: HWND, text: &str) {
    // The balloon text is limited, the shell truncates it as well.
    let truncated: String = text.chars().take(BALLOON_TEXT_LIMIT).collect();
    let mut info = [0u16; 256];
    for (index, unit) in truncated.encode_utf16().take(info.len()).enumerate() {
        info[index] = unit;
    }

    let notification = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: TRAY_ICON_ID,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_INFO,
        szInfo: info,
        szInfoTitle: title_buffer(WINDOW_TITLE),
        ..Default::default()
    };

    // SAFETY: the notification data is fully initialised.
    let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &notification) }.as_bool();
    if !shown {
        eprintln!("[snapall] warning: the balloon could not be shown");
    }
}

/// Registers the global hotkeys. A hotkey that is already owned by another
/// application is reported but does not stop the app.
fn register_hotkeys(window: HWND) {
    let settings = Settings::load();
    register_hotkeys_with(window, &settings);
}

/// Registers the global hotkeys described by the given settings.
fn register_hotkeys_with(window: HWND, settings: &Settings) {
    if settings.region_vk != 0 {
        // MOD_NOREPEAT keeps a held key from firing the action repeatedly.
        // SAFETY: the window is valid and the id is unique.
        let result = unsafe {
            RegisterHotKey(
                Some(window),
                HOTKEY_REGION,
                HOT_KEY_MODIFIERS(settings.region_mods | MOD_NOREPEAT.0),
                settings.region_vk,
            )
        };
        if result.is_err() {
            eprintln!(
                "[snapall] warning: the region hotkey (Alt+Shift+F) could not be registered, \
                 another application is probably using it"
            );
            notify("区域截图快捷键注册失败，可能被其它程序占用。");
        }
    }

    if settings.active_vk != 0 {
        // MOD_NOREPEAT keeps a held key from firing the action repeatedly.
        // SAFETY: the window is valid and the id is unique.
        let result = unsafe {
            RegisterHotKey(
                Some(window),
                HOTKEY_ACTIVE_WINDOW,
                HOT_KEY_MODIFIERS(settings.active_mods | MOD_NOREPEAT.0),
                settings.active_vk,
            )
        };
        if result.is_err() {
            eprintln!(
                "[snapall] warning: the active-window hotkey (PrintScreen) is already \
                 owned by another application"
            );
            notify("活动窗口快捷键注册失败，可能被其它程序占用。");
        }
    }
}

/// Releases the global hotkeys again.
fn unregister_hotkeys(window: HWND) {
    // SAFETY: the window is valid; unregistering an unknown id is harmless.
    unsafe {
        let _ = UnregisterHotKey(Some(window), HOTKEY_REGION);
        let _ = UnregisterHotKey(Some(window), HOTKEY_ACTIVE_WINDOW);
    }
}

/// Loads the embedded application icon for the tray.
fn load_tray_icon(instance: HINSTANCE) -> HICON {
    // MAKEINTRESOURCE is not exposed by the `windows` crate; the resource id
    // travels in the low 16 bits of the pointer.
    let resource = PCWSTR(ICON_RESOURCE_ID as *const u16);
    // SAFETY: the resource id is valid and the module is the running exe.
    match unsafe { LoadImageW(Some(instance), resource, IMAGE_ICON, 0, 0, LR_DEFAULTSIZE) } {
        Ok(handle) => {
            eprintln!(
                "[snapall] tray icon resource {ICON_RESOURCE_ID} loaded (handle {})",
                handle.0 as usize
            );
            HICON(handle.0)
        }
        Err(error) => {
            // The tray entry is still added, just without an icon.
            eprintln!(
                "[snapall] warning: the tray icon resource {ICON_RESOURCE_ID} could not be \
                 loaded: {error}"
            );
            HICON(std::ptr::null_mut())
        }
    }
}

/// Builds the NUL-padded tooltip of the tray icon.
fn tip_buffer(text: &str) -> [u16; 128] {
    let mut tip = [0u16; 128];
    for (index, unit) in text.encode_utf16().enumerate() {
        if index >= tip.len() {
            break;
        }
        tip[index] = unit;
    }
    tip
}

/// Builds the NUL-padded title of a balloon.
fn title_buffer(text: &str) -> [u16; 64] {
    let mut title = [0u16; 64];
    for (index, unit) in text.encode_utf16().enumerate() {
        if index >= title.len() {
            break;
        }
        title[index] = unit;
    }
    title
}

/// A NUL-terminated UTF-16 copy of `text`.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
