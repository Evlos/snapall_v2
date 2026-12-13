//! The application shell.
//!
//! The app is tray-resident: it starts without any window, keeps a hidden
//! Win32 thread alive for the tray icon and the global hotkeys, and opens
//! short-lived windows for the cropper, the settings dialog and the floating
//! reference image.

use crate::capture::screen::capture_virtual_screen;
use crate::capture::window::capture_window;
use crate::pipeline::publish_image;
use crate::win::agent::{AppCommand, AgentHandle};
use crate::win::elevation;
use crate::win::instance::{
    acquire_single_instance, acquire_single_instance_waiting, release_single_instance,
};
use crate::win::process::foreground_process_name;
use crate::win::registry::Settings;
use anyhow::{Context, Result};
use gpui::{App, AsyncApp};
use std::time::Duration;
use windows::Win32::Foundation::RECT;

/// Starts the application.
///
/// Returns once the GPUI event loop has ended.
pub fn run() -> Result<()> {
    let settings = Settings::load();

    // Elevating is the default: capturing other processes' windows and
    // writing into protected directories both need it. The elevation is
    // requested by starting an elevated copy of this executable. That copy
    // waits for this instance to hand over the single-instance mutex.
    if settings.elevate && !elevation::is_elevated() {
        // The mutex is taken first, so that a second launch does not start a
        // second elevated copy.
        if !acquire_single_instance()? {
            eprintln!("[snapall] another instance is already running");
            // The app has no window, so the running instance shows the
            // balloon; the user has to see that nothing happened.
            crate::win::agent::notify("程序已在运行。");
            return Ok(());
        }

        match elevation::relaunch_elevated() {
            Ok(()) => {
                // The elevated copy takes over; this instance steps aside.
                release_single_instance();
                return Ok(());
            }
            Err(error) => {
                // The user declined the UAC prompt. Carry on unelevated
                // rather than not starting at all.
                eprintln!("[snapall] warning: could not start an elevated copy: {error}");
            }
        }
    } else if !acquire_single_instance_waiting(Duration::from_secs(5))? {
        eprintln!("[snapall] another instance is already running");
        // The app has no window, so the running instance shows the balloon;
        // the user has to see that nothing happened.
        crate::win::agent::notify("程序已在运行。");
        return Ok(());
    }

    let (sender, receiver) = async_channel::unbounded::<AppCommand>();

    // The agent thread owns the tray icon and the hotkeys. It has to outlive
    // the GPUI app, so the handle is kept in a global slot.
    let agent = crate::win::agent::spawn(sender).context("could not start the tray agent")?;
    AGENT_HANDLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .replace(agent);

    // The first run gets a hint about the hotkeys, so that the user knows
    // that the app is running in the background.
    if !crate::win::registry::first_run_shown() {
        crate::win::registry::set_first_run_shown();
        crate::win::agent::notify(
            "SnapAll 已在后台运行：Alt+Shift+F 区域截图，Print Screen 活动窗口截图。",
        );
    }

    gpui_platform::application()
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            // The overlay mode of the self test opens the cropper with an
            // example selection, so that the result can be looked at.
            if crate::selftest::mode() == Some(crate::selftest::Mode::Overlay) {
                open_example(cx);
            }

            // The commands arrive on the agent thread; hop them onto the GPUI
            // thread so that the windows are opened there.
            let receiver = receiver.clone();
            cx.spawn(async move |cx: &mut AsyncApp| {
                while let Ok(command) = receiver.recv().await {
                    eprintln!("[snapall] received {command:?}");
                    cx.update(|cx| dispatch(command, cx));
                }
            })
            .detach();
        });

    Ok(())
}

/// The running tray agent. Stored globally so that it is dropped (and the
/// tray icon removed) when the app shuts down.
static AGENT_HANDLE: std::sync::Mutex<Option<AgentHandle>> = std::sync::Mutex::new(None);

/// Runs a command that the user triggered through the tray menu or a hotkey.
fn dispatch(command: AppCommand, cx: &mut App) {
    eprintln!("[snapall] command {command:?}");
    match command {
        AppCommand::Region => capture_region(cx),
        AppCommand::ActiveWindow => capture_active_window(cx),
        AppCommand::FullScreen => capture_full_screen(cx),
        AppCommand::Settings => open_settings(cx),
        AppCommand::Quit => quit(cx),
    }
}

/// Opens the cropper with an example selection, for the self test.
fn open_example(cx: &mut App) {
    let capture = match crate::capture::screen::capture_virtual_screen() {
        Ok(capture) => capture,
        Err(error) => {
            eprintln!("[snapall] the screen could not be captured: {error}");
            return;
        }
    };

    crate::ui::cropper::open_example(cx, capture, "selftest".to_string());

    // The example closes itself after a while, and the app quits afterwards.
    let duration = crate::selftest::overlay_duration();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(duration));
        crate::ui::cropper::close_window();
        std::thread::sleep(std::time::Duration::from_millis(300));
        crate::win::agent::quit();
    });
}

/// Captures the screen and opens the cropper on top of it.
///
/// The capture stays inside the area of the primary scale factor: a window
/// that spans monitors with different scale factors cannot show the screen
/// pixel by pixel, and the pixels the user selects have to be the pixels that
/// are saved.
fn capture_region(cx: &mut App) {
    let process_name = foreground_process_name().unwrap_or_else(|| "unknown".to_string());

    let area = crate::capture::screen::uniform_scale_rect();
    let capture = match crate::capture::screen::capture_rect(
        area.left,
        area.top,
        area.right - area.left,
        area.bottom - area.top,
    ) {
        Ok(capture) => capture,
        Err(error) => {
            eprintln!("[snapall] the screen could not be captured: {error}");
            return;
        }
    };

    let (virtual_left, virtual_top, virtual_width, virtual_height) =
        crate::capture::screen::virtual_screen_rect();
    let covers_everything = area.left <= virtual_left
        && area.top <= virtual_top
        && area.right >= virtual_left + virtual_width
        && area.bottom >= virtual_top + virtual_height;

    crate::ui::cropper::open(cx, capture, process_name, covers_everything);
}

/// Captures the window that currently has the focus and saves it right away.
fn capture_active_window(cx: &mut App) {
    // The rules of the original app: the foreground window, but never one of
    // our own windows, and never a window that cannot be shown.
    let Some(hwnd) = crate::win::window::resolve_active_window() else {
        eprintln!("[snapall] there is no active window to capture");
        return;
    };
    // The screenshot is filed under the process of the window that was
    // captured, not under the process that happens to be in front.
    let process_name = crate::win::process::process_name_for_window(hwnd)
        .or_else(foreground_process_name)
        .unwrap_or_else(|| "unknown".to_string());

    let settings = Settings::load();
    let capture = match capture_window(hwnd, settings.exclude_frame) {
        Ok(capture) => capture,
        Err(error) => {
            eprintln!("[snapall] the active window could not be captured: {error}");
            return;
        }
    };

    save_capture(&capture, &process_name);
    let _ = cx;
}

/// Captures the whole screen and saves it right away.
fn capture_full_screen(cx: &mut App) {
    let process_name = foreground_process_name().unwrap_or_else(|| "unknown".to_string());

    let capture = match capture_virtual_screen() {
        Ok(capture) => capture,
        Err(error) => {
            eprintln!("[snapall] the screen could not be captured: {error}");
            return;
        }
    };

    save_capture(&capture, &process_name);
    let _ = cx;
}

/// Writes a finished screenshot to disk and publishes it.
fn save_capture(capture: &crate::capture::CapturedScreen, process_name: &str) {
    let settings = Settings::load();

    // The toast is placed on the monitor the capture came from, so the
    // rectangle has to carry the position of the capture in the virtual
    // screen.
    let screen_rect = RECT {
        left: capture.origin_x,
        top: capture.origin_y,
        right: capture.origin_x + capture.image.width as i32,
        bottom: capture.origin_y + capture.image.height as i32,
    };

    match publish_image(&capture.image, process_name, &settings, screen_rect) {
        Ok(path) => {
            eprintln!("[snapall] saved {}", path.display());
        }
        Err(error) => {
            eprintln!("[snapall] the screenshot could not be saved: {error}");
        }
    }
}

/// Opens the settings dialog.
///
/// The dialog runs on its own thread and hands the result over a channel, so
/// that the GPUI thread is never blocked while it is open.
fn open_settings(cx: &mut App) {
    let receiver = crate::ui::settings::open();

    cx.spawn(async move |cx| {
        // The user may cancel the dialog, then there is nothing to do.
        let Ok(Some(settings)) = receiver.recv().await else {
            return;
        };

        let _ = cx.update(|_| {
            // The hotkeys may have changed, so the agent has to register them
            // again.
            if let Err(error) = crate::win::agent::reload_hotkeys(&settings) {
                eprintln!(
                    "[snapall] warning: the hotkeys could not be re-registered: {error}"
                );
            }
        });
    })
    .detach();
}

/// Quits the app.
fn quit(cx: &mut App) {
    // Stopping the agent removes the tray icon.
    let agent = AGENT_HANDLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(mut agent) = agent {
        agent.stop();
    }

    cx.quit();
}
