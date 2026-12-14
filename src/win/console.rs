//! The standard handles of a GUI program.
//!
//! A program that is built as a GUI subsystem program has no console of its
//! own. When it is started from the explorer the standard handles are not
//! valid at all, and a program that writes to them fails: the write returns
//! an error, and older Rust versions turn that error into a panic.
//!
//! The diagnostics of this program are written with `eprintln!`, so the
//! handles are pointed at the null device here. The output is lost, but that
//! is the price of a program without a console window; the same information
//! is written to the debugger by the tray agent.
//!
//! When the program is started from a terminal (which is how the self tests
//! are run) the handles are valid and are left alone, so the output of the
//! self tests still reaches the terminal.

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
};

/// Points the standard handles at the null device if they are not valid.
///
/// Does nothing when the program was started from a terminal, so that the
/// output of the self tests stays readable.
pub fn redirect_to_null() {
    for handle in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        if !is_valid(handle) {
            if let Ok(null) = open_null() {
                // SAFETY: the handle was just opened and is a valid file
                // handle for the rest of the process.
                let _ = unsafe { SetStdHandle(handle, null) };
            }
        }
    }
}

/// Whether the given standard handle can be written to.
fn is_valid(handle: windows::Win32::System::Console::STD_HANDLE) -> bool {
    // SAFETY: querying a standard handle has no side effects.
    match unsafe { GetStdHandle(handle) } {
        Ok(value) => value != HANDLE::default() && !value.is_invalid(),
        Err(_) => false,
    }
}

/// Opens the null device, which swallows everything written to it.
fn open_null() -> windows::core::Result<HANDLE> {
    let name: Vec<u16> = "NUL".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the name is a NUL-terminated string that outlives the call.
    unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            windows::Win32::Foundation::GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
}
