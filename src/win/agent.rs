//! The background agent: a dedicated Win32 thread that owns the tray icon and
//! the global hotkeys, and reports user actions back to the app.

use anyhow::Result;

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

/// Handle to the running agent thread. Dropping it stops the thread.
pub struct AgentHandle {
    _private: (),
}

/// Starts the agent thread. `commands` receives every user action.
pub fn spawn(commands: async_channel::Sender<AppCommand>) -> Result<AgentHandle> {
    todo!()
}
