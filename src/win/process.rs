//! Lookups for the foreground window and the process that owns it.

/// Name (without extension) of the process owning the foreground window.
pub fn foreground_process_name() -> Option<String> {
    todo!()
}

/// Name (without extension) of the process owning `hwnd`.
pub fn process_name_for_window(hwnd: isize) -> Option<String> {
    todo!()
}

/// The foreground window handle, as a raw `HWND` value.
pub fn foreground_window() -> Option<isize> {
    todo!()
}
