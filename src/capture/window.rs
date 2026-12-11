//! Active-window capture via `PrintWindow`.

use crate::capture::CapturedScreen;
use anyhow::Result;

/// Captures the window identified by the raw `HWND` value.
///
/// Falls back to cropping the on-screen pixels when `PrintWindow` yields an
/// empty (all-black) frame, which is what happens for most DirectX and
/// self-drawn windows.
pub fn capture_window(hwnd: isize) -> Result<CapturedScreen> {
    todo!()
}
