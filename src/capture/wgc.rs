//! Window capture via Windows Graphics Capture.
//!
//! WGC asks the compositor for the window's own swap chain, so it works for
//! DirectX and other GPU-rendered windows where `PrintWindow` returns black,
//! and it does not stall the game's rendering the way a GDI blit does.

use crate::image::BgraImage;
use anyhow::{anyhow, bail, Result};
use std::ffi::c_void;
use std::sync::mpsc;
use std::time::{Duration, Instant};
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

/// How much longer we wait for a frame that carries something, when the
/// first frame turned out to be empty.
const CONTENT_TIMEOUT: Duration = Duration::from_millis(1500);

/// Every n-th pixel is looked at when a frame is checked for content.
const SAMPLE_STEP: usize = 64;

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

/// A frame of the capture: its size, its pixels and whether it carries
/// anything at all.
type CapturedFrame = (u32, u32, Vec<u8>, bool);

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
    let control = <Frames as GraphicsCaptureApiHandler>::start_free_threaded(settings)
        .map_err(|e| anyhow!("could not start the graphics capture: {e}"))?;

    let chosen = match first_frame(&rx) {
        Some(frame) => frame,
        None => {
            // Always tear the capture down, whether we got a frame or not.
            let _ = control.stop();
            return Err(anyhow!("no frame arrived from the graphics capture"));
        }
    };

    // Always tear the capture down.
    let _ = control.stop();

    let (width, height, bytes) = chosen;
    let mut image = BgraImage::from_bgra(width, height, bytes)?;
    // The compositor's alpha channel says nothing; a transparent pixel would
    // be a hole in the thumbnail and in the clipboard.
    image.set_opaque_alpha();
    Ok(image)
}

/// Waits for a frame, preferring one that carries something.
///
/// The compositor can hand out an empty surface before the window has
/// presented anything, and that surface would be a blank picture. When the
/// first frame is empty, a little longer is waited for a frame with content.
fn first_frame(rx: &mpsc::Receiver<CapturedFrame>) -> Option<(u32, u32, Vec<u8>)> {
    let first = rx.recv_timeout(FRAME_TIMEOUT).ok()?;
    if first.3 {
        return Some((first.0, first.1, first.2));
    }

    let deadline = Instant::now() + CONTENT_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(frame) if frame.3 => return Some((frame.0, frame.1, frame.2)),
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    Some((first.0, first.1, first.2))
}

/// A handler that copies out the frames of the capture.
///
/// The first frame is always handed over, even when it is empty: it is the
/// fallback when the window really shows one single colour. Every later
/// frame is only handed over when it carries something, and the capture is
/// stopped as soon as such a frame arrives.
struct Frames {
    tx: Option<mpsc::Sender<CapturedFrame>>,
    /// The first frame has been sent.
    sent_first: bool,
}

impl GraphicsCaptureApiHandler for Frames {
    type Flags = mpsc::Sender<CapturedFrame>;
    type Error = anyhow::Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self {
            tx: Some(ctx.flags),
            sent_first: false,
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
        let bytes = buffer.as_nopadding_buffer()?;

        // The check runs on the buffer itself: a frame of a game that renders
        // 60 pictures a second must not be copied around for nothing.
        let carries_content = has_content(bytes);
        if carries_content || !self.sent_first {
            if let Some(tx) = self.tx.as_ref() {
                // The receiver is unbounded, so this never blocks the capture
                // thread.
                let _ = tx.send((width, height, bytes.to_vec(), carries_content));
            }
            self.sent_first = true;
        }
        if carries_content {
            capture_control.stop();
        }
        Ok(())
    }
}

/// Whether the picture holds more than one colour.
///
/// Only every n-th pixel is looked at: the answer is the same for a picture
/// that shows something, and the check stays cheap for a big frame.
fn has_content(bytes: &[u8]) -> bool {
    let mut first: Option<[u8; 3]> = None;
    for pixel in bytes.chunks_exact(4).step_by(SAMPLE_STEP) {
        let colour = [pixel[0], pixel[1], pixel[2]];
        match first {
            None => first = Some(colour),
            Some(seen) if seen != colour => return true,
            _ => {}
        }
    }
    false
}
