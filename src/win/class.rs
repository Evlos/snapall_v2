//! Window class registration.
//!
//! Windows copies the class name while the class is registered, so the buffer
//! that holds the name only has to outlive that single call. Handing
//! `RegisterClassW` a pointer to a buffer that has already been dropped
//! registers the class under whatever the freed memory happens to contain,
//! and creating a window of it later fails with "class not found".
//!
//! [`RegisteredClass`] owns the name and hands it back, so a caller cannot
//! name the class with anything but the name that was registered.

use anyhow::{anyhow, Result};
use windows::core::{Error, HRESULT, PCWSTR};
use windows::Win32::Foundation::{GetLastError, HINSTANCE, ERROR_CLASS_ALREADY_EXISTS};
use windows::Win32::UI::WindowsAndMessaging::{RegisterClassW, UnregisterClassW, WNDCLASSW};

/// A window class that is registered with the window manager.
///
/// The name of the class is kept alive for as long as this value exists, and
/// it is the only name the windows of the class may be created with.
pub struct RegisteredClass {
    /// The NUL-terminated UTF-16 name of the class.
    name: Vec<u16>,
}

impl RegisteredClass {
    /// The name of the class, for creating windows of it.
    pub fn name(&self) -> PCWSTR {
        PCWSTR(self.name.as_ptr())
    }
}

/// Registers a window class.
///
/// The class name is taken from `name` and replaces the name in `class`: the
/// buffer that holds it lives in this function, so it always outlives the
/// registration.
///
/// Registering a class that is registered already is not an error. The app
/// opens the same class more than once — the toast window for every
/// screenshot, the settings dialog every time it is opened — and the windows
/// of an already registered class stay usable.
///
/// Any other failure is reported, so a class that could not be registered is
/// not mistaken later on for a class that is missing.
pub fn register(name: &str, class: WNDCLASSW) -> Result<RegisteredClass> {
    let buffer = wide(name);
    let class = WNDCLASSW {
        lpszClassName: PCWSTR(buffer.as_ptr()),
        ..class
    };

    // SAFETY: the class description is fully initialised and the name buffer
    // outlives the call.
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        // SAFETY: reading the error of the thread, right after the failed call.
        let last_error = unsafe { GetLastError() };
        if last_error != ERROR_CLASS_ALREADY_EXISTS {
            return Err(anyhow!(
                "could not register the window class {name}: {}",
                Error::from_hresult(HRESULT::from_win32(last_error.0))
            ));
        }
    }

    Ok(RegisteredClass { name: buffer })
}

/// Removes a window class again.
///
/// Only the classes that are registered for the lifetime of the process are
/// removed; the toast and the settings dialog leave theirs in place, because
/// they are registered again on the next use.
pub fn unregister(name: &str, instance: HINSTANCE) {
    let buffer = wide(name);
    // SAFETY: the class was registered for this instance, and the name buffer
    // outlives the call.
    let _ = unsafe { UnregisterClassW(PCWSTR(buffer.as_ptr()), Some(instance)) };
}

/// A NUL-terminated UTF-16 copy of `text`.
///
/// The buffer has to stay alive for as long as Windows may read it, which is
/// why the callers keep it in a variable of their own.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
