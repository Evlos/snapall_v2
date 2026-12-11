//! Lookups for the foreground window and the process that owns it.

use std::path::Path;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// Name (without extension) of the process owning the foreground window.
pub fn foreground_process_name() -> Option<String> {
    foreground_window().and_then(process_name_for_window)
}

/// Name (without extension) of the process owning `hwnd`.
pub fn process_name_for_window(hwnd: isize) -> Option<String> {
    if hwnd == 0 {
        return None;
    }
    // SAFETY: the handle comes from the window manager, so it is either valid
    // or null (which is rejected above).
    unsafe {
        let window = HWND(hwnd as *mut std::ffi::c_void);
        let mut process_id: u32 = 0;
        GetWindowThreadProcessId(window, Some(&mut process_id));
        if process_id == 0 {
            return None;
        }

        let process = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) {
            Ok(process) => process,
            Err(_) => return None,
        };
        let mut buffer = vec![0u16; 32768];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        result.ok()?;

        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        Path::new(&path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
    }
}

/// The foreground window handle, as a raw `HWND` value.
pub fn foreground_window() -> Option<isize> {
    // SAFETY: querying the foreground window has no preconditions.
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        None
    } else {
        Some(window.0 as isize)
    }
}
