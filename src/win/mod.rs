//! Win32 support layer: tray icon, global hotkeys, clipboard, registry settings,
//! elevation and foreground-process lookup.

pub mod agent;
pub mod clipboard;
pub mod elevation;
pub mod instance;
pub mod process;
pub mod registry;

pub use agent::{AppCommand, AgentHandle};
pub use instance::acquire_single_instance;
