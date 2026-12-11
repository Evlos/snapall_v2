//! Single-instance guard.
//!
//! The mutex is created once per process and deliberately kept open for the
//! lifetime of the process: closing it would release the name and let a
//! second copy start.

use anyhow::{Context, Result};
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;

/// Name of the mutex that marks a running instance.
const MUTEX_NAME: &str = r"Local\SnapAllV2";

/// Handle of the mutex owned by this process, kept open on purpose.
static INSTANCE_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Tries to become the single running instance.
///
/// Returns `true` when this process owns the instance and `false` when
/// another instance is already running.
pub fn acquire_single_instance() -> Result<bool> {
    let name: Vec<u16> = MUTEX_NAME.encode_utf16().chain(std::iter::once(0)).collect();

    // SAFETY: the name is a NUL-terminated UTF-16 buffer that outlives the call.
    let created = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) };
    // The error code has to be read right after the call, before anything else
    // can overwrite it.
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let handle = created.context("could not create the single-instance mutex")?;

    if already_exists {
        // The mutex belongs to the other instance; ours is a second handle.
        // SAFETY: the handle was created by this call and is not shared.
        let _ = unsafe { CloseHandle(handle) };
        return Ok(false);
    }

    INSTANCE_HANDLE.store(handle.0, Ordering::SeqCst);
    Ok(true)
}
