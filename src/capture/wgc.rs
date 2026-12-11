//! Window capture via Windows Graphics Capture.
//!
//! WGC asks the compositor for the window's own swap chain, so it works for
//! DirectX and other GPU-rendered windows where `PrintWindow` returns black,
//! and it does not stall the game's rendering the way a GDI blit does.

use crate::image::BgraImage;
use anyhow::{anyhow, bail, Result};
use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

/// Windows 10 2004, the first build with the Windows Graphics Capture API
/// usable for arbitrary application windows.
const MIN_BUILD: u32 = 19041;

/// How long we wait for the compositor to hand us a first frame.
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether Windows Graphics Capture is usable on this system.
pub fn is_supported() -> bool {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // RtlGetVersion is the only variant that is not faked by the application
    // compatibility layer, so it reports the real build number.
    let status: NTSTATUS = unsafe { RtlGetVersion(&mut info) };
    if status.0 != 0 {
        return false;
    }
    info.dwMajorVersion > 10 || (info.dwMajorVersion == 10 && info.dwBuildNumber >= MIN_BUILD)
}

/// Captures a single frame of the window identified by the raw `HWND` value.
///
/// This path talks to the compositor instead of the window itself, so it also
/// captures DirectX and other GPU-rendered windows, for which `PrintWindow`
/// returns an all-black frame. It is best-effort: any failure is reported as
/// an error and the caller is expected to fall back to
/// [`crate::capture::window::capture_window`].
pub fn capture_window(hwnd: isize) -> Result<BgraImage> {
    if !is_supported() {
        bail!("Windows Graphics Capture requires Windows 10 build {MIN_BUILD} or newer");
    }

    let (tx, rx) = mpsc::channel();
    let window = Window::from_raw_hwnd(hwnd as *mut c_void);
    let settings = Settings::new(
        window,
        CursorCaptureSettings::Default,
        DrawBorderSettings::Default,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        tx,
    );

    // The free-threaded entry point keeps the compositor's message loop on its
    // own thread, so we do not monopolise the caller's thread.
    let control = <OneShot as GraphicsCaptureApiHandler>::start_free_threaded(settings)
        .map_err(|e| anyhow!("could not start the graphics capture: {e}"))?;

    let frame = rx.recv_timeout(FRAME_TIMEOUT);
    // Always tear the capture down, whether we got a frame or not.
    let _ = control.stop();

    let (width, height, bytes) =
        frame.map_err(|e| anyhow!("no frame arrived from the graphics capture: {e}"))?;

    BgraImage::from_bgra(width, height, bytes)
}

/// A handler that copies out exactly one frame and then stops the capture.
struct OneShot {
    tx: Option<mpsc::Sender<(u32, u32, Vec<u8>)>>,
}

impl GraphicsCaptureApiHandler for OneShot {
    type Flags = mpsc::Sender<(u32, u32, Vec<u8>)>;
    type Error = anyhow::Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self {
            tx: Some(ctx.flags),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        capture_control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let mut buffer = frame.buffer()?;
        let width = buffer.width();
        let height = buffer.height();
        let bytes = buffer.as_nopadding_buffer()?.to_vec();

        if let Some(tx) = self.tx.take() {
            // The receiver is unbounded, so this never blocks the capture thread.
            let _ = tx.send((width, height, bytes));
        }
        capture_control.stop();
        Ok(())
    }
}
