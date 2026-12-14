//! The command line self tests.
//!
//! They prove the behaviour of the app without a user in front of it, the
//! same way the original app does it: every mode prints one line per
//! assertion and the exit code is 0 when everything passed.

use crate::capture::screen::capture_virtual_screen;
use crate::capture::window::capture_window;
use crate::image::BgraImage;
use crate::marks::{draw_marks, Mark, MarkKind};
use crate::save::{save_dir_for, save_jpeg, timestamp_name};
use crate::ui::cropper::{pick_bubble_rect, pick_toolbar_rect, CropRegion, History, Snapshot};
use crate::win::effects::{shutter_wav, toast_size};
use crate::win::registry::Settings;

/// The modes of the self test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The capture, the annotations and the save.
    Selftest,
    /// The configuration in the registry.
    Config,
    /// The shutter sound and the thumbnail.
    Effects,
    /// The rules of the cropper.
    Cropper,
    /// The capture of a window.
    Window,
    /// The cropper with an example selection, for the eye.
    Overlay,
    /// What is under the mouse right now.
    Pick,
}

/// The mode the app was started with, if it was a self test.
static MODE: std::sync::Mutex<Option<Mode>> = std::sync::Mutex::new(None);

/// The duration of the overlay mode, in milliseconds.
static OVERLAY_MS: std::sync::Mutex<u64> = std::sync::Mutex::new(4000);

/// Reads the mode out of the command line.
///
/// The arguments are normalised before they are compared, so that
/// `--selftest` and `"--selftest"` are the same.
pub fn mode_from_args<I: Iterator<Item = String>>(args: I) -> Option<Mode> {
    let mut args = args.map(|argument| normalize(&argument)).peekable();

    while let Some(argument) = args.next() {
        let mode = match argument.as_str() {
            "--selftest" => Some(Mode::Selftest),
            "--selftest-config" => Some(Mode::Config),
            "--selftest-effects" => Some(Mode::Effects),
            "--selftest-cropper" => Some(Mode::Cropper),
            "--selftest-window" => Some(Mode::Window),
            "--selftest-pick" => Some(Mode::Pick),
            "--overlaytest" => {
                // The duration is optional.
                if let Some(duration) = args.peek() {
                    if let Ok(milliseconds) = duration.parse::<u64>() {
                        let _ = args.next();
                        let mut overlay = OVERLAY_MS
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        *overlay = milliseconds;
                    }
                }
                Some(Mode::Overlay)
            }
            _ => None,
        };

        if mode.is_some() {
            *MODE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = mode;
            return mode;
        }
    }

    None
}

/// The mode the app was started with.
pub fn mode() -> Option<Mode> {
    *MODE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The duration of the overlay mode, in milliseconds.
pub fn overlay_duration() -> u64 {
    *OVERLAY_MS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Trims the whitespace and the outer quotes of an argument.
fn normalize(argument: &str) -> String {
    let trimmed = argument.trim();
    let trimmed = trimmed.strip_prefix('"').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('"').unwrap_or(trimmed);
    trimmed.trim().to_string()
}

/// The result of the assertions.
struct Report {
    failed: u32,
}

impl Report {
    fn new() -> Self {
        Self { failed: 0 }
    }

    /// Checks one thing and prints the result.
    fn check(&mut self, name: &str, passed: bool) {
        if passed {
            println!("PASS {name}");
        } else {
            println!("FAIL {name}");
            self.failed += 1;
        }
    }

    /// Checks one thing with its value, for the cases where the value matters.
    fn check_value(&mut self, name: &str, passed: bool, value: impl std::fmt::Display) {
        if passed {
            println!("PASS {name} value={value}");
        } else {
            println!("FAIL {name} value={value}");
            self.failed += 1;
        }
    }

    /// Prints the summary and returns the exit code.
    fn finish(&self, what: &str) -> i32 {
        if self.failed == 0 {
            println!("{what} RESULT failed=0");
            0
        } else {
            println!("{what} RESULT failed={}", self.failed);
            1
        }
    }
}

/// Runs the self test of the given mode.
pub fn run(mode: Mode) -> i32 {
    match mode {
        Mode::Selftest => selftest(),
        Mode::Config => config(),
        Mode::Effects => effects(),
        Mode::Cropper => cropper(),
        Mode::Window => window(),
        // The overlay mode needs the window of the app, so it is started by
        // the app itself.
        Mode::Overlay => 0,
        Mode::Pick => pick(),
    }
}

/// What is under the mouse right now.
///
/// The recognition is asynchronous and happens in the background, so this
/// prints what the picker finds at the position of the mouse.
fn pick() -> i32 {
    let mut report = Report::new();

    // The picker needs COM.
    // SAFETY: the thread is not initialised yet.
    let _ = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
    };

    let mut cursor = windows::Win32::Foundation::POINT::default();
    // SAFETY: the point is a valid out-parameter.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor);
    }
    let point = (cursor.x, cursor.y);
    println!("INFO the mouse is at {x},{y}", x = point.0, y = point.1);

    let started = std::time::Instant::now();
    let window = crate::pick::window::pick_window(point);
    println!("INFO the window was found in {:?}", started.elapsed());
    match &window {
        Some(info) => println!(
            "INFO window hwnd={} rect={:?} title={:?}",
            info.hwnd, info.rect, info.title
        ),
        None => println!("INFO no window under the mouse"),
    }
    report.check("a-window-is-found", window.is_some());

    let started = std::time::Instant::now();
    let element = match &window {
        Some(info) => crate::pick::element::pick_element(info.hwnd, point, info.rect),
        None => None,
    };
    println!("INFO the element was found in {:?}", started.elapsed());
    match &element {
        Some(info) => println!(
            "INFO element hwnd={} rect={:?} name={:?} kind={:?}",
            info.hwnd, info.rect, info.name, info.kind
        ),
        None => println!("INFO no element under the mouse"),
    }

    // The window of the application in front is used as well: a game has no
    // elements at all, so the mouse may be over a window that cannot have
    // any.
    // SAFETY: the window comes from the window manager.
    let foreground = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    let foreground = crate::win::window::to_handle(foreground.0 as isize);
    if !crate::win::window::is_own_process(foreground) {
        if let Some(rect) = crate::win::window::window_bounds(foreground) {
            let centre = (
                (rect.left + rect.right) / 2,
                (rect.top + rect.bottom) / 2,
            );
            let element = crate::pick::element::pick_element(foreground.0 as isize, centre, rect);
            match &element {
                Some(info) => println!(
                    "INFO element of the foreground window rect={:?} name={:?} kind={:?}",
                    info.rect, info.name, info.kind
                ),
                None => println!("INFO the foreground window has no element"),
            }
            println!(
                "INFO the foreground window has {} element",
                if element.is_some() { "an" } else { "no" }
            );
        }
    }

    // Every window that could be picked, and the element in it.
    let windows = crate::pick::window::list_windows();
    println!("INFO there are {} windows to pick", windows.len());
    let mut with_element = 0;
    for info in windows.iter().take(1) {
        for line in crate::pick::element::tree(info.hwnd, 2) {
            println!("INFO tree of {:?}: {}", info.title, line);
        }
    }
    for info in windows.iter().take(40) {
        let centre = (
            (info.rect.left + info.rect.right) / 2,
            (info.rect.top + info.rect.bottom) / 2,
        );
        if let Some(element) = crate::pick::element::pick_element(info.hwnd, centre, info.rect) {
            with_element += 1;
            println!(
                "INFO window {:?} has the element {:?} ({:?})",
                info.title, element.name, element.kind
            );
        }
    }
    println!("INFO {with_element} of the windows have an element");
    println!(
        "INFO the element recognition is {}",
        if with_element > 0 {
            "working"
        } else {
            "not finding anything (a window without UI Automation has no elements)"
        }
    );

    report.finish("PICK_SELFTEST")
}

/// The capture, the annotations and the save.
fn selftest() -> i32 {
    let mut report = Report::new();

    let capture = match capture_virtual_screen() {
        Ok(capture) => capture,
        Err(error) => {
            println!("SELFTEST FAIL reason=screen-capture-failed detail={error}");
            return 2;
        }
    };
    let (width, height) = (capture.image.width, capture.image.height);
    report.check_value("screen-captured", width > 0 && height > 0, format!("{width}x{height}"));

    // A red arrow and a red rectangle.
    let marks = [
        Mark {
            kind: MarkKind::Arrow,
            a: (100.0, 100.0),
            b: (400.0, 300.0),
            color: 0x0000_00FF,
        },
        Mark {
            kind: MarkKind::Rect,
            a: (100.0, 400.0),
            b: (500.0, 700.0),
            color: 0x0000_00FF,
        },
    ];

    let mut image = capture.image.clone();
    draw_marks(&mut image, &marks);

    // The annotations have to change the picture.
    report.check(
        "marks-are-drawn",
        image.data != capture.image.data,
    );

    let settings = Settings::load();
    // The self test has a folder of its own, so that it does not mix with the
    // screenshots of the user.
    let directory = save_dir_for(&settings.save_root, "selftest", true);
    let path = match save_jpeg(
        &directory,
        &timestamp_name(),
        &image,
        settings.jpeg_quality,
    ) {
        Ok(path) => path,
        Err(error) => {
            println!("SELFTEST FAIL reason=save-failed detail={error}");
            return 3;
        }
    };

    report.check("the-file-exists", path.exists());

    let written = std::fs::read(&path).unwrap_or_default();
    report.check(
        "the-file-is-a-jpeg",
        written.len() > 2 && written[0] == 0xFF && written[1] == 0xD8,
    );

    println!(
        "SELFTEST OK path={} screen={}x{} quality={}",
        path.display(),
        width,
        height,
        settings.jpeg_quality
    );
    report.finish("SELFTEST")
}

/// The configuration in the registry.
fn config() -> i32 {
    let mut report = Report::new();

    // The value of the user is put back at the end.
    let original = crate::win::registry::read_value("MarkColor");

    // A fresh installation has no value, and the colour has to be red.
    let _ = crate::win::registry::delete_value("MarkColor");
    let color = Settings::load().mark_color;
    report.check_value(
        "missing-value",
        color == crate::win::registry::DEFAULT_MARK_COLOR,
        format!("0x{color:08X}"),
    );

    // A colour that was written has to be read back unchanged.
    let _ = crate::win::registry::write_dword_value("MarkColor", 0x00FF_0000);
    let color = Settings::load().mark_color;
    report.check_value("blue-value", color == 0x00FF_0000, format!("0x{color:08X}"));

    let _ = crate::win::registry::write_dword_value("MarkColor", 0x0000_0000);
    let color = Settings::load().mark_color;
    report.check_value("black-value", color == 0x0000_0000, format!("0x{color:08X}"));

    // The value of the user is put back.
    match original {
        Some(value) => {
            let _ = crate::win::registry::write_dword_value("MarkColor", value);
            let color = Settings::load().mark_color;
            report.check_value("the-value-is-restored", color == value, format!("0x{color:08X}"));
        }
        None => {
            let _ = crate::win::registry::delete_value("MarkColor");
            report.check("the-value-is-restored", true);
        }
    }

    report.finish("CONFIG_SELFTEST")
}

/// The shutter sound and the thumbnail.
fn effects() -> i32 {
    let mut report = Report::new();

    // The sound.
    let wav = shutter_wav();
    report.check(
        "the-sound-is-a-wave-file",
        wav.len() > 44 && &wav[0..4] == b"RIFF" && &wav[8..12] == b"WAVE",
    );
    report.check_value(
        "the-sound-is-48000-hz",
        u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]) == 48_000,
        u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
    );
    report.check_value(
        "the-sound-is-16-bit-mono",
        u16::from_le_bytes([wav[22], wav[23]]) == 1 && u16::from_le_bytes([wav[34], wav[35]]) == 16,
        format!(
            "channels={} bits={}",
            u16::from_le_bytes([wav[22], wav[23]]),
            u16::from_le_bytes([wav[34], wav[35]])
        ),
    );

    let samples: Vec<i16> = wav[44..]
        .chunks_exact(2)
        .map(|sample| i16::from_le_bytes([sample[0], sample[1]]))
        .collect();
    let duration = samples.len() as u64 * 1000 / 48_000;
    report.check_value("the-sound-is-232-ms", duration == 232, duration);

    let peak = samples
        .iter()
        .fold(0i16, |peak, sample| peak.max(sample.abs()));
    report.check_value("the-sound-is-loud-enough", peak >= 20_000, peak);

    // The sound really plays.
    let played = unsafe {
        windows::Win32::Media::Audio::PlaySoundW(
            windows::core::PCWSTR(wav.as_ptr() as *const u16),
            None,
            windows::Win32::Media::Audio::SND_MEMORY | windows::Win32::Media::Audio::SND_SYNC,
        )
    };
    report.check_value("the-sound-plays", played.as_bool(), played.as_bool());

    // The thumbnail.
    let image = BgraImage::new(1920, 1080);
    let (width, height) = toast_size(&image, 96);
    report.check_value(
        "the-thumbnail-fits",
        width <= 240 && height <= 160,
        format!("{width}x{height}"),
    );

    let (width, height) = toast_size(&image, 192);
    report.check_value(
        "the-thumbnail-follows-the-dpi",
        width == 480 && height == 270,
        format!("{width}x{height}"),
    );

    let small = BgraImage::new(100, 50);
    let (width, height) = toast_size(&small, 96);
    report.check_value(
        "a-small-thumbnail-is-blown-up-twice",
        width == 200 && height == 100,
        format!("{width}x{height}"),
    );

    report.finish("EFFECTS_SELFTEST")
}

/// The rules of the cropper.
fn cropper() -> i32 {
    let mut report = Report::new();

    // The toolbar follows the selection.
    let selection = CropRegion {
        left: 100,
        top: 100,
        right: 200,
        bottom: 200,
    };
    let toolbar = pick_toolbar_rect(Some(selection), 1000, 800, 372, 52);
    report.check_value(
        "the-toolbar-is-below-the-selection",
        toolbar.left == 210 && toolbar.top == 210,
        format!("{},{}", toolbar.left, toolbar.top),
    );

    // The toolbar does not cover the corner of the selection.
    report.check(
        "the-toolbar-keeps-its-distance",
        toolbar.left - selection.right >= 10,
    );

    // The size bubble avoids the toolbar.
    let bubble = pick_bubble_rect(selection, 100, 24, toolbar, 1000, 800);
    report.check(
        "the-size-bubble-avoids-the-toolbar",
        !overlaps(bubble, toolbar),
    );

    // The history holds the selection and the annotations on one timeline.
    let mut history = History::new();
    report.check("the-history-starts-empty", !history.can_undo());

    history.push(Snapshot {
        region: Some(selection),
        marks: Vec::new(),
    });
    report.check("the-first-step-can-be-undone", history.can_undo());
    report.check("the-first-step-cannot-be-redone", !history.can_redo());

    history.push(Snapshot {
        region: Some(selection),
        marks: vec![Mark {
            kind: MarkKind::Arrow,
            a: (0.0, 0.0),
            b: (10.0, 10.0),
            color: 0x0000_00FF,
        }],
    });
    report.check("the-annotations-are-undoable-too", history.can_undo());

    let undone = history.undo();
    report.check(
        "the-undo-takes-the-annotations-away",
        undone.is_some_and(|snapshot| snapshot.marks.is_empty()),
    );
    report.check("the-redo-is-there", history.can_redo());

    // A step that does not change anything is not a step.
    let before = history.current().clone();
    history.push(before.clone());
    report.check(
        "a-step-without-a-change-is-ignored",
        history.current() == &before && history.can_undo(),
    );

    // The branch of the history is cut when something new is done.
    history.undo();
    history.push(Snapshot {
        region: Some(CropRegion {
            left: 300,
            top: 300,
            right: 400,
            bottom: 400,
        }),
        marks: Vec::new(),
    });
    report.check("the-redo-branch-is-cut", !history.can_redo());

    report.finish("CROPPER_SELFTEST")
}

/// The capture of a window.
fn window() -> i32 {
    let mut report = Report::new();

    let Some((hwnd, width, height)) = crate::selftest_window::create_test_window() else {
        println!("SELFTEST FAIL reason=the-test-window-could-not-be-created");
        return 4;
    };

    let capture = match capture_window(hwnd, false) {
        Ok(capture) => capture,
        Err(error) => {
            println!("SELFTEST FAIL reason=capture-failed detail={error}");
            crate::selftest_window::destroy_test_window(hwnd);
            return 4;
        }
    };

    // Without the title bar and the frame the picture is smaller. A window
    // with a title bar is needed for that: a popup window has no frame.
    let Some((captioned, _, _)) = crate::selftest_window::create_test_window_with_caption() else {
        println!("SELFTEST FAIL reason=the-test-window-could-not-be-created");
        crate::selftest_window::destroy_test_window(hwnd);
        return 4;
    };
    let with_frame = match capture_window(captioned, false) {
        Ok(capture) => capture,
        Err(error) => {
            println!("SELFTEST FAIL reason=capture-failed detail={error}");
            crate::selftest_window::destroy_test_window(hwnd);
            crate::selftest_window::destroy_test_window(captioned);
            return 4;
        }
    };
    let without_frame = match capture_window(captioned, true) {
        Ok(capture) => capture,
        Err(error) => {
            println!("SELFTEST FAIL reason=capture-failed detail={error}");
            crate::selftest_window::destroy_test_window(hwnd);
            crate::selftest_window::destroy_test_window(captioned);
            return 4;
        }
    };
    crate::selftest_window::destroy_test_window(captioned);
    report.check_value(
        "the-client-area-is-smaller",
        without_frame.image.width < with_frame.image.width
            && without_frame.image.height < with_frame.image.height,
        format!(
            "with-frame={}x{} without-frame={}x{}",
            with_frame.image.width,
            with_frame.image.height,
            without_frame.image.width,
            without_frame.image.height
        ),
    );

    report.check_value(
        "the-window-has-the-right-size",
        capture.image.width == width as u32 && capture.image.height == height as u32,
        format!("{}x{}", capture.image.width, capture.image.height),
    );

    // The pixels of the window have to be the colour the window painted.
    let picture = is_window_picture(&capture.image);
    report.check_value(
        "the-pixels-are-the-colour-of-the-window",
        picture,
        format!(
            "centre={:?} quarter={:?}",
            capture.image.pixel(width as u32 / 2, height as u32 / 2),
            capture.image.pixel(width as u32 / 4, height as u32 / 4)
        ),
    );

    // The negative control: the full screen must not be taken for the window.
    let screen = capture_virtual_screen().ok();
    let rejected = match &screen {
        Some(screen) => !is_window_picture(&screen.image),
        None => true,
    };
    report.check("the-full-screen-is-rejected", rejected);

    crate::selftest_window::destroy_test_window(hwnd);

    report.finish("WINDOW_SELFTEST")
}

/// Whether the two rectangles overlap.
fn overlaps(a: CropRegion, b: CropRegion) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// Whether the image is the picture of the test window.
///
/// The size has to match and the pixels have to be the colour the window
/// painted; the full screen is rejected because of the size.
pub fn is_window_picture(image: &BgraImage) -> bool {
    const WIDTH: u32 = 420;
    const HEIGHT: u32 = 260;
    /// The colour of the test window, in BGRA: RGB(32, 96, 168).
    const COLOR: [u8; 4] = [168, 96, 32, 0xFF];

    if image.width != WIDTH || image.height != HEIGHT {
        return false;
    }

    let samples = [(WIDTH / 2, HEIGHT / 2), (WIDTH / 4, HEIGHT / 4)];
    samples
        .iter()
        .all(|(x, y)| image.pixel(*x, *y) == COLOR)
}
