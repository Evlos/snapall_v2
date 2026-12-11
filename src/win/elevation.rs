//! Administrator-elevation handling.

use anyhow::{anyhow, Result};
use std::path::PathBuf;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Whether the current process runs with an elevated token.
pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: the token handle is a valid out-parameter.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if opened.is_err() {
        return false;
    }

    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned: u32 = 0;
    // SAFETY: the buffer matches the size of `TOKEN_ELEVATION`.
    let result = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut std::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    // SAFETY: the token was opened by this function.
    let _ = unsafe { CloseHandle(token) };

    result.is_ok() && elevation.TokenIsElevated != 0
}

/// Path of the running executable.
pub fn current_exe() -> Result<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    // SAFETY: the buffer is a valid, writable UTF-16 buffer.
    let length = unsafe { GetModuleFileNameW(None, &mut buffer) };
    if length == 0 {
        return Err(anyhow!("could not determine the path of the running executable"));
    }
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    Ok(PathBuf::from(path))
}

/// Relaunches the current executable elevated and returns once the elevated
/// process has been started.
pub fn relaunch_elevated() -> Result<()> {
    let exe = current_exe()?;
    let verb = wide("runas");
    let file = wide(exe.as_os_str().to_string_lossy().as_ref());

    // SAFETY: the verb and the file name are NUL-terminated UTF-16 buffers that
    // outlive the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns a value greater than 32 on success; anything else
    // is an error code.
    if (result.0 as isize) <= 32 {
        return Err(anyhow!(
            "could not relaunch {} elevated (ShellExecuteW returned {})",
            exe.display(),
            result.0 as isize
        ));
    }
    Ok(())
}

/// A NUL-terminated UTF-16 copy of `text`.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
