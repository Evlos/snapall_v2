//! Administrator-elevation handling.

use anyhow::Result;
use std::path::PathBuf;

/// Whether the current process runs with an elevated token.
pub fn is_elevated() -> bool {
    todo!()
}

/// Path of the running executable.
pub fn current_exe() -> Result<PathBuf> {
    todo!()
}

/// Relaunches the current executable elevated and returns once the elevated
/// process has been started.
pub fn relaunch_elevated() -> Result<()> {
    todo!()
}
