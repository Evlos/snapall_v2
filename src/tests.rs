//! End-to-end tests of the capture, save and clipboard pipeline.

use crate::capture::screen::capture_virtual_screen;
use crate::image::BgraImage;
use crate::marks::{Mark, MarkKind};
use crate::pipeline::{publish_image, render_region};
use crate::win::clipboard::copy_bgra_to_clipboard;
use crate::win::registry::Settings;
use std::sync::Mutex;

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_DIB;

/// The clipboard is a global resource, so the tests that use it have to run
/// one after the other.
static CLIPBOARD: Mutex<()> = Mutex::new(());

/// Reads the `CF_DIB` image that is currently on the clipboard.
///
/// Returns the header fields and the raw pixel bytes.
fn read_clipboard_dib() -> Option<(i32, i32, Vec<u8>)> {
    // Another application may hold the clipboard, so the open is retried.
    let mut opened = false;
    for _ in 0..12 {
        // SAFETY: the clipboard is opened and closed around the read.
        unsafe {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    if !opened {
        return None;
    }

    // SAFETY: the clipboard is opened and closed around the read.
    unsafe {

        let handle = GetClipboardData(CF_DIB.0 as u32).ok()?;
        let global = HGLOBAL(handle.0);
        let pointer = GlobalLock(global);
        if pointer.is_null() {
            let _ = CloseClipboard();
            return None;
        }

        let header = std::slice::from_raw_parts(pointer as *const u8, 40);
        let width = i32::from_le_bytes(header[4..8].try_into().unwrap());
        let height = i32::from_le_bytes(header[8..12].try_into().unwrap());
        let bit_count = u16::from_le_bytes(header[14..16].try_into().unwrap());
        let compression = u32::from_le_bytes(header[16..20].try_into().unwrap());

        let pixel_bytes = (width.unsigned_abs() as usize) * (height.unsigned_abs() as usize) * 4;
        // The pixels start right behind the header.
        let pixels = std::slice::from_raw_parts(pointer as *const u8, 40 + pixel_bytes)
            [40..]
            .to_vec();

        let _ = GlobalUnlock(global);
        let _ = CloseClipboard();

        // The header has to describe an uncompressed 32-bit bottom-up bitmap.
        assert_eq!(bit_count, 32, "CF_DIB must be 32 bits per pixel");
        assert_eq!(compression, 0, "CF_DIB must be uncompressed");

        Some((width, height, pixels))
    }
}

/// A small image with a known pattern.
fn test_image() -> BgraImage {
    let width = 64u32;
    let height = 48u32;
    let mut image = BgraImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            // BGRA: a red/green gradient with an opaque alpha.
            image.set_pixel(x, y, [(x * 4) as u8, (y * 5) as u8, 0x20, 0xFF]);
        }
    }
    image
}

#[test]
fn clipboard_round_trip_keeps_the_pixels() {
    let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let image = test_image();

    copy_bgra_to_clipboard(&image).expect("the image could not be copied");

    let (width, height, pixels) = read_clipboard_dib().expect("the clipboard holds no CF_DIB");
    assert_eq!(width, image.width as i32);
    assert_eq!(height, image.height as i32);

    // The DIB is bottom-up, so the last row of the DIB is the first row of
    // the image.
    let stride = image.width as usize * 4;
    for y in 0..image.height as usize {
        let source = &image.data[y * stride..(y + 1) * stride];
        let target = &pixels[(image.height as usize - 1 - y) * stride..][..stride];

        // The colours have to match exactly.
        for x in 0..image.width as usize {
            assert_eq!(
                &source[x * 4..x * 4 + 3],
                &target[x * 4..x * 4 + 3],
                "row {y}, column {x} differs"
            );
        }
    }

    // The alpha byte has to be zero, otherwise the image would show up
    // transparent in other applications.
    assert!(
        pixels.chunks_exact(4).all(|pixel| pixel[3] == 0),
        "the alpha byte must be zero"
    );
}

#[test]
fn the_capture_has_an_opaque_alpha_channel() {
    let capture = capture_virtual_screen().expect("the screen could not be captured");
    assert!(
        capture
            .image
            .data
            .chunks_exact(4)
            .all(|pixel| pixel[3] == 0xFF),
        "every captured pixel has to be opaque"
    );
}

#[test]
fn rendering_a_region_crops_the_capture() {
    let capture = capture_virtual_screen().expect("the screen could not be captured");
    assert!(capture.image.width > 0 && capture.image.height > 0);

    let region = windows::Win32::Foundation::RECT {
        left: 10,
        top: 20,
        right: 110,
        bottom: 70,
    };
    let rendered = render_region(&capture, region, &[]).expect("the region could not be rendered");

    assert_eq!(rendered.width, 100);
    assert_eq!(rendered.height, 50);

    // The rendered pixels have to be the very same pixels the capture holds.
    let source = capture
        .image
        .crop(10, 20, 100, 50)
        .expect("the region lies inside the capture");
    assert_eq!(rendered.data, source.data);
}

#[test]
fn rendering_a_region_draws_the_marks() {
    let capture = capture_virtual_screen().expect("the screen could not be captured");
    let region = windows::Win32::Foundation::RECT {
        left: 0,
        top: 0,
        right: 200,
        bottom: 200,
    };

    let plain = render_region(&capture, region, &[]).expect("the region could not be rendered");
    let marked = render_region(
        &capture,
        region,
        &[Mark {
            kind: MarkKind::Rect,
            a: (20.0, 20.0),
            b: (180.0, 180.0),
            color: 0x0000_00FF,
        }],
    )
    .expect("the region could not be rendered");

    assert_eq!(plain.width, marked.width);
    assert_eq!(plain.height, marked.height);
    assert_ne!(
        plain.data, marked.data,
        "the annotation must change the rendered image"
    );
}

#[test]
fn saving_writes_a_jpeg_into_the_save_directory() {
    let image = test_image();
    let settings = Settings::load();

    // A directory of its own, so that the test does not touch the user's
    // screenshots.
    let directory = std::env::temp_dir().join("snapall-v2-save-test");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("the test directory could not be created");

    let path = crate::save::save_jpeg(
        &directory,
        &crate::save::timestamp_name(),
        &image,
        settings.jpeg_quality,
    )
    .expect("the image could not be saved");

    assert!(path.exists(), "the screenshot was not written");
    assert_eq!(path.extension().and_then(|e| e.to_str()), Some("jpg"));

    let written = std::fs::read(&path).expect("the screenshot could not be read");
    let decoded = image::load_from_memory(&written).expect("the screenshot is not a valid image");
    assert_eq!(decoded.width(), image.width);
    assert_eq!(decoded.height(), image.height);

    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn publishing_copies_the_image_to_the_clipboard() {
    let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let image = test_image();
    let settings = Settings::load();

    // Clear the clipboard first, so that a leftover image cannot make the
    // test pass by accident.
    copy_bgra_to_clipboard(&BgraImage::new(1, 1)).expect("the clipboard could not be cleared");

    let directory = std::env::temp_dir().join("snapall-v2-publish-test");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("the test directory could not be created");

    let mut settings = settings.clone();
    settings.save_root = directory.to_string_lossy().to_string();
    settings.auto_copy_on_save = true;

    let screen_rect = windows::Win32::Foundation::RECT {
        left: 0,
        top: 0,
        right: image.width as i32,
        bottom: image.height as i32,
    };

    let path = publish_image(&image, "testprocess", &settings, screen_rect)
        .expect("the image could not be published");

    assert!(path.exists(), "the screenshot was not written");

    let (width, height, _) = read_clipboard_dib().expect("the clipboard holds no CF_DIB");
    assert_eq!(width, image.width as i32);
    assert_eq!(height, image.height as i32);

    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn a_registered_window_class_can_create_a_window() {
    // The class name has to stay alive while the class is registered. When it
    // does not, the class is registered under a garbage name and the window
    // cannot be created afterwards, which is what the settings dialog and the
    // thumbnail toast used to suffer from.
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
    };

    unsafe extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.expect("no module handle");
    let instance = HINSTANCE(module.0);

    let class_name = "SnapAllV2TestWindowClass";
    let class = crate::win::class::register(
        class_name,
        WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            ..Default::default()
        },
    )
    .expect("the window class could not be registered");

    // Registering the same class again has to stay harmless: the app opens
    // the same class more than once.
    crate::win::class::register(
        class_name,
        WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            ..Default::default()
        },
    )
    .expect("registering the window class twice must not fail");

    let title: Vec<u16> = "test".encode_utf16().chain(std::iter::once(0)).collect();
    let window = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.name(),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    };
    assert!(window.is_ok(), "the window of the registered class was not created");
}

/// The geometry rules of the cropper.
///
/// The cropper draws and reacts on the GPUI thread, but every rule about
/// where a selection may be and where the toolbar and the size bubble go is a
/// pure function, so it can be checked without a window.
mod cropper_geometry {
    use crate::ui::cropper::{
        clamp_region, enforce_min_size, move_region, pick_bubble_rect, pick_toolbar_rect,
        region_from_drag, resize_region, CropRegion, Handle, MIN_CROP_SIZE, TB_GAP,
    };

    /// A capture of 1000 x 800 device pixels.
    const WIDTH: i32 = 1000;
    const HEIGHT: i32 = 800;

    fn region(left: i32, top: i32, right: i32, bottom: i32) -> CropRegion {
        CropRegion {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_selection_may_not_leave_the_capture() {
        let clamped = clamp_region(region(-50, -20, 1200, 900), WIDTH, HEIGHT);
        assert_eq!(clamped, region(0, 0, WIDTH, HEIGHT));
    }

    #[test]
    fn a_selection_keeps_its_minimum_size() {
        // Dragging the left handle past the right one would make the
        // selection vanish; it keeps its minimum size instead.
        let sized = enforce_min_size(region(100, 100, 102, 100), WIDTH, HEIGHT);
        assert_eq!(sized.width(), MIN_CROP_SIZE);
        assert_eq!(sized.height(), MIN_CROP_SIZE);
        assert_eq!(sized.right, 100 + MIN_CROP_SIZE);
    }

    #[test]
    fn a_selection_grows_towards_the_inside_of_the_capture() {
        // There is no room to the right, so the selection grows to the left.
        let sized = enforce_min_size(region(WIDTH - 2, 0, WIDTH, 10), WIDTH, HEIGHT);
        assert_eq!(sized.left, WIDTH - MIN_CROP_SIZE);
        assert_eq!(sized.right, WIDTH);
    }

    #[test]
    fn moving_a_selection_stops_at_the_edge() {
        let moved = move_region(region(0, 0, 100, 100), (-50, -50), WIDTH, HEIGHT);
        assert_eq!(moved, region(0, 0, 100, 100));

        let moved = move_region(region(0, 0, 100, 100), (10_000, 0), WIDTH, HEIGHT);
        assert_eq!(moved, region(WIDTH - 100, 0, WIDTH, 100));
    }

    #[test]
    fn a_drag_outside_of_the_capture_is_clamped() {
        let dragged = region_from_drag((10, 10), (5000, 5000), WIDTH, HEIGHT);
        assert_eq!(dragged, region(10, 10, WIDTH, HEIGHT));
    }

    #[test]
    fn resizing_a_handle_is_clamped_and_keeps_the_minimum_size() {
        // The bottom right handle is dragged far outside of the capture.
        let resized = resize_region(
            region(10, 10, 100, 100),
            Handle::BottomRight,
            (5000, 5000),
            WIDTH,
            HEIGHT,
        );
        assert_eq!(resized, region(10, 10, WIDTH, HEIGHT));

        // The right handle is dragged past the left one.
        let resized = resize_region(
            region(10, 10, 100, 100),
            Handle::Right,
            (0, 50),
            WIDTH,
            HEIGHT,
        );
        assert_eq!(resized.width(), MIN_CROP_SIZE);
        assert_eq!(resized.left, 10);
    }

    #[test]
    fn the_toolbar_takes_the_first_candidate_that_fits() {
        let selection = region(100, 100, 200, 200);
        let toolbar = pick_toolbar_rect(Some(selection), WIDTH, HEIGHT, 372, 52);
        assert_eq!(
            toolbar,
            region(
                200 + TB_GAP,
                200 + TB_GAP,
                200 + TB_GAP + 372,
                200 + TB_GAP + 52
            )
        );

        // A selection at the right edge: the toolbar cannot go to the right,
        // so it goes below the selection.
        let selection = region(WIDTH - 50, 100, WIDTH, 200);
        let toolbar = pick_toolbar_rect(Some(selection), WIDTH, HEIGHT, 372, 52);
        assert_eq!(toolbar.left, WIDTH - 372);
        assert_eq!(toolbar.top, 200 + TB_GAP);
    }

    #[test]
    fn the_toolbar_falls_back_to_the_corner_of_the_screen() {
        // A selection that fills the whole screen: no candidate fits.
        let selection = region(0, 0, WIDTH, HEIGHT);
        let toolbar = pick_toolbar_rect(Some(selection), WIDTH, HEIGHT, 372, 52);
        assert_eq!(toolbar, region(WIDTH - 372, HEIGHT - 52, WIDTH, HEIGHT));
    }

    #[test]
    fn the_size_bubble_avoids_the_toolbar() {
        // A selection at the right edge: the toolbar has to go below it,
        // aligned with its right edge, and the bubble would end up underneath
        // it. So the bubble goes above the selection instead.
        let selection = region(WIDTH - 100, 100, WIDTH, 200);
        let toolbar = pick_toolbar_rect(Some(selection), WIDTH, HEIGHT, 372, 52);
        assert_eq!(toolbar.top, 200 + TB_GAP);

        let bubble = pick_bubble_rect(selection, 100, 24, toolbar, WIDTH, HEIGHT);
        assert_eq!(bubble, region(WIDTH - 100, 100 - 6 - 24, WIDTH, 100 - 6));
    }

    #[test]
    fn the_size_bubble_stays_inside_the_capture() {
        // A selection at the bottom right: only the corner of the selection
        // is left for the bubble.
        let selection = region(WIDTH - 50, HEIGHT - 50, WIDTH, HEIGHT);
        let toolbar = region(0, 0, 10, 10);
        let bubble = pick_bubble_rect(selection, 100, 24, toolbar, WIDTH, HEIGHT);
        assert!(bubble.left >= 0 && bubble.top >= 0);
        assert!(bubble.right <= WIDTH && bubble.bottom <= HEIGHT);
    }
}

/// The hotkey recording of the settings dialog.
///
/// The keys of a child control never reach the dialog window itself, so the
/// recording happens in a subclass procedure that is installed on the
/// button. This test checks that a key press for a focused child control
/// really shows up in such a subclass.
mod hotkey_recording {
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW,
        TranslateMessage, WM_KEYDOWN, WNDCLASSW, WS_CHILD, WS_OVERLAPPED, WS_VISIBLE,
    };

    /// The virtual key code of F9.
    const VK_F9: u32 = 0x78;

    /// The key that the subclass procedure saw.
    static SEEN: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// The subclass procedure of the button.
    unsafe extern "system" fn subclass_proc(
        button: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _reference: usize,
    ) -> LRESULT {
        if message == WM_KEYDOWN {
            SEEN.store((wparam.0 & 0xFF) as u32, Ordering::SeqCst);
            return LRESULT(0);
        }
        unsafe { DefSubclassProc(button, message, wparam, lparam) }
    }

    #[test]
    fn a_key_press_shows_up_in_the_subclass_of_the_focused_control() {
        SEEN.store(0, Ordering::SeqCst);

        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.expect("no module handle");
        let instance = HINSTANCE(module.0);

        let class = crate::win::class::register(
            "SnapAllV2HotkeyTestWindow",
            WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                ..Default::default()
            },
        )
        .expect("the window class could not be registered");

        let title: Vec<u16> = "test".encode_utf16().chain(std::iter::once(0)).collect();
        let parent = unsafe {
            CreateWindowExW(
                Default::default(),
                class.name(),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .expect("the window could not be created");

        // The button is the control that has the focus, like the hotkey
        // button of the settings dialog.
        let button_class: Vec<u16> = "BUTTON".encode_utf16().chain(std::iter::once(0)).collect();
        let button = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(button_class.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                10,
                10,
                Some(parent),
                None,
                Some(instance),
                None,
            )
        }
        .expect("the button could not be created");
        let _ = unsafe { SetFocus(Some(button)) };

        // The subclass is what the settings dialog uses to see the keys of
        // the hotkey buttons.
        let subclassed = unsafe { SetWindowSubclass(button, Some(subclass_proc), 1, 0) };
        assert!(
            subclassed.as_bool(),
            "the subclass could not be installed on the button"
        );

        // The system posts the key press to the window that has the focus:
        // the virtual key code is the message's wParam, the parameters hold
        // the repeat count (1), the scan code and the key state flags.
        let posted = unsafe {
            PostMessageW(
                Some(button),
                WM_KEYDOWN,
                WPARAM(VK_F9 as usize),
                LPARAM(1),
            )
        };
        assert!(posted.is_ok(), "the key press could not be posted");

        // The message loop of the settings dialog.
        let mut message = windows::Win32::UI::WindowsAndMessaging::MSG::default();
        for _ in 0..100 {
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 <= 0 {
                break;
            }
            if SEEN.load(Ordering::SeqCst) != 0 {
                break;
            }
            let _ = unsafe { TranslateMessage(&message) };
            unsafe { DispatchMessageW(&message) };
        }

        // SAFETY: the button is alive.
        unsafe {
            let _ = RemoveWindowSubclass(button, Some(subclass_proc), 1);
        }

        assert_eq!(
            SEEN.load(Ordering::SeqCst),
            VK_F9,
            "the key press must be seen by the subclass of the button"
        );
    }
}

/// The effects that play after a screenshot was saved.
///
/// The shutter sound and the thumbnail are the visible proof that a
/// screenshot was taken, so their parameters are pinned down here.
mod save_effects {
    use crate::image::BgraImage;
    use crate::win::effects::{shutter_wav, toast_size};

    /// The sample rate of the shutter sound.
    const RATE: u32 = 48_000;

    /// The samples of the WAV file, without the header.
    fn samples(wav: &[u8]) -> Vec<i16> {
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");

        let data = &wav[44..];
        data.chunks_exact(2)
            .map(|sample| i16::from_le_bytes([sample[0], sample[1]]))
            .collect()
    }

    #[test]
    fn the_shutter_sound_has_the_expected_wav_header() {
        let wav = shutter_wav();

        // 48000 Hz, 16 bit, mono.
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1, "PCM");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "mono");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            RATE
        );
        assert_eq!(
            u32::from_le_bytes([wav[28], wav[29], wav[30], wav[31]]),
            RATE * 2,
            "byte rate"
        );
        assert_eq!(u16::from_le_bytes([wav[32], wav[33]]), 2, "block align");
        assert_eq!(
            u16::from_le_bytes([wav[34], wav[35]]),
            16,
            "bits per sample"
        );
    }

    #[test]
    fn the_shutter_sound_is_a_quarter_of_a_second_long() {
        let wav = shutter_wav();
        let samples = samples(wav);

        // 11150 samples at 48 kHz.
        assert_eq!(samples.len() as u32, 11_150);
        assert_eq!(samples.len() as u32 * 1000 / RATE, 232);
        assert_eq!(wav.len(), 44 + samples.len() * 2);
    }

    #[test]
    fn the_shutter_sound_starts_with_a_click() {
        let wav = shutter_wav();
        let samples = samples(wav);

        let peak = |from_ms: u32, to_ms: u32| -> i16 {
            let from = (RATE * from_ms / 1000) as usize;
            let to = (RATE * to_ms / 1000) as usize;
            samples[from..to]
                .iter()
                .fold(0i16, |peak, sample| peak.max(sample.abs()))
        };

        // The sound starts with the click and fades out.
        let click = peak(0, 10);
        let tail = peak(200, 232);

        assert!(click > 0, "the click is missing");
        assert!(
            tail < click,
            "the sound has to fade out, click={click} tail={tail}"
        );
    }

    #[test]
    fn the_shutter_sound_is_loud_enough() {
        let wav = shutter_wav();
        let samples = samples(wav);

        let peak = samples
            .iter()
            .fold(0i16, |peak, sample| peak.max(sample.abs()));
        // The sound is not normalised, but it must still be audible.
        assert!(peak >= 20_000, "the sound is too quiet, peak={peak}");
    }

    #[test]
    fn the_thumbnail_is_scaled_by_the_dpi_of_the_monitor() {
        let image = BgraImage::new(1920, 1080);

        // At 100 % the thumbnail is at most 240 x 160 pixels.
        assert_eq!(toast_size(&image, 96), (240, 135));

        // At 200 % it is twice as big.
        assert_eq!(toast_size(&image, 192), (480, 270));
    }

    #[test]
    fn a_small_thumbnail_is_blown_up_at_most_twice() {
        let image = BgraImage::new(100, 50);
        assert_eq!(toast_size(&image, 96), (200, 100));
    }

    #[test]
    fn a_large_thumbnail_is_shrunk_to_the_box() {
        let image = BgraImage::new(4000, 3000);
        let (width, height) = toast_size(&image, 96);
        assert!(width <= 240, "the thumbnail is too wide: {width}");
        assert!(height <= 160, "the thumbnail is too tall: {height}");
        // The aspect ratio is kept.
        assert_eq!(width, 213);
        assert_eq!(height, 160);
    }
}

/// The helpers that the cropper and the save pipeline share.
mod shared_helpers {
    use crate::marks::{mark_segments, Mark, MarkKind};
    use crate::win::process::sanitize_process_name;

    #[test]
    fn the_characters_that_may_not_be_in_a_folder_name_are_replaced() {
        assert_eq!(sanitize_process_name("notepad"), "notepad");
        assert_eq!(
            sanitize_process_name("a<b>c:d\"e/f\\g|h?i*j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_process_name("with\ttab"), "with_tab");
    }

    #[test]
    fn a_rectangle_is_stroked_as_an_outline() {
        let mark = Mark {
            kind: MarkKind::Rect,
            a: (10.0, 20.0),
            b: (110.0, 60.0),
            color: 0x0000_00FF,
        };

        let segments = mark_segments(mark);
        assert_eq!(segments.len(), 4);
        // The right and the bottom edge are exclusive, like in GDI.
        assert_eq!(segments[0].from, (10.0, 20.0));
        assert_eq!(segments[0].to, (109.0, 20.0));
        assert_eq!(segments[1].to, (109.0, 59.0));
        assert_eq!(segments[2].to, (10.0, 59.0));
        assert_eq!(segments[3].to, (10.0, 20.0));
    }

    #[test]
    fn an_arrow_is_a_shaft_with_two_barbs() {
        let mark = Mark {
            kind: MarkKind::Arrow,
            a: (0.0, 0.0),
            b: (100.0, 0.0),
            color: 0x0000_00FF,
        };

        let segments = mark_segments(mark);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].from, (0.0, 0.0));
        assert_eq!(segments[0].to, (100.0, 0.0));
        // Both barbs start at the head of the arrow.
        assert_eq!(segments[1].from, (100.0, 0.0));
        assert_eq!(segments[2].from, (100.0, 0.0));
        // They point backwards, one up and one down.
        assert!(segments[1].to.0 < 100.0);
        assert!(segments[2].to.0 < 100.0);
        assert!(segments[1].to.1 < 0.0);
        assert!(segments[2].to.1 > 0.0);
    }

    #[test]
    fn a_too_small_mark_is_not_drawn() {
        let mark = Mark {
            kind: MarkKind::Rect,
            a: (10.0, 10.0),
            b: (10.5, 10.5),
            color: 0x0000_00FF,
        };
        assert!(mark_segments(mark).is_empty());
    }
}

/// The rules of the recognition.
mod recognition {
    use crate::pick::element::{clip_to, is_better, is_browser_class, is_pickable, ElementCandidate, ElementInfo};
    use crate::pick::window::{contains, WindowInfo};
    use crate::ui::cropper::{
        merge_element, resolve_target, subtract, window_result_invalidates_element, Suggestion,
    };
    use windows::Win32::Foundation::RECT;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn element(left: i32, top: i32, right: i32, bottom: i32) -> ElementInfo {
        ElementInfo {
            hwnd: 1,
            rect: rect(left, top, right, bottom),
            name: "test".to_string(),
            kind: "元素".to_string(),
        }
    }

    fn window(hwnd: isize, left: i32, top: i32, right: i32, bottom: i32) -> WindowInfo {
        WindowInfo {
            hwnd,
            rect: rect(left, top, right, bottom),
            title: "window".to_string(),
        }
    }

    fn candidate(left: i32, top: i32, right: i32, bottom: i32, depth: u32) -> ElementCandidate {
        ElementCandidate {
            rect: rect(left, top, right, bottom),
            depth,
        }
    }

    #[test]
    fn a_point_is_inside_a_rectangle() {
        assert!(contains(rect(10, 10, 20, 20), (10, 10)));
        assert!(contains(rect(10, 10, 20, 20), (19, 19)));
        // The right and the bottom edge belong to the next rectangle.
        assert!(!contains(rect(10, 10, 20, 20), (20, 20)));
        assert!(!contains(rect(10, 10, 20, 20), (9, 10)));
    }

    #[test]
    fn the_smaller_element_wins() {
        let big = candidate(0, 0, 400, 300, 1);
        let small = candidate(10, 10, 200, 100, 1);

        assert!(is_better(&small, &big));
        // The bigger one does not replace the smaller one.
        assert!(!is_better(&big, &small));
        // The same size is fine as well.
        assert!(!is_better(&small.clone(), &small));
    }

    #[test]
    fn the_deeper_element_wins_when_they_are_the_same_size() {
        let shallow = candidate(0, 0, 200, 100, 1);
        let deep = candidate(0, 0, 200, 100, 2);

        assert!(is_better(&deep, &shallow));
        assert!(!is_better(&shallow, &deep));
    }

    #[test]
    fn an_element_is_clipped_to_the_visible_area_of_its_window() {
        // A page that has to be scrolled: only the visible part counts.
        let clipped = clip_to(rect(0, 0, 1200, 5000), rect(0, 0, 1200, 600));
        assert_eq!(clipped, Some(rect(0, 0, 1200, 600)));
        // An element that is not visible at all is dropped.
        assert_eq!(clip_to(rect(2000, 2000, 3000, 3000), rect(0, 0, 1200, 600)), None);
    }

    #[test]
    fn the_title_bar_is_not_an_element() {
        // The title bar belongs to the window: the cursor on it gives the
        // window, not the title bar.
        assert!(!is_pickable(
            rect(0, 0, 800, 40),
            windows::Win32::UI::Accessibility::UIA_TitleBarControlTypeId
        ));
        // A button is left out as well, even when it is big enough.
        assert!(!is_pickable(
            rect(0, 0, 200, 100),
            windows::Win32::UI::Accessibility::UIA_ButtonControlTypeId
        ));
    }

    #[test]
    fn the_browsers_are_recognised_by_their_class_name() {
        assert!(is_browser_class("Chrome_WidgetWin_1"));
        assert!(is_browser_class("Edge_WidgetWin_1"));
        assert!(is_browser_class("MozillaWindowClass"));
        assert!(!is_browser_class("Qt6121QWindowIcon"));
        assert!(!is_browser_class("SDL_app"));
        assert!(!is_browser_class("ConsoleWindowClass"));
    }

    #[test]
    fn the_element_survives_a_mouse_move_inside_of_it() {
        let current = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: Some(element(100, 100, 300, 200)),
            point: (150, 150),
        };
        let next = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: None,
            point: (160, 160),
        };

        assert!(!window_result_invalidates_element(&current, &next));
    }

    #[test]
    fn the_element_is_dropped_when_the_mouse_leaves_it() {
        let current = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: Some(element(100, 100, 300, 200)),
            point: (150, 150),
        };
        let next = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: None,
            point: (400, 400),
        };

        assert!(window_result_invalidates_element(&current, &next));
    }

    #[test]
    fn the_element_is_dropped_when_another_window_is_found() {
        let current = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: Some(element(100, 100, 300, 200)),
            point: (150, 150),
        };
        let next = Suggestion {
            window: Some(window(2, 0, 0, 800, 600)),
            element: None,
            point: (150, 150),
        };

        assert!(window_result_invalidates_element(&current, &next));
    }

    #[test]
    fn an_element_of_another_window_is_not_shown() {
        let mut current = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: None,
            point: (150, 150),
        };

        // The element was found in another window.
        let mut other = element(100, 100, 300, 200);
        other.hwnd = 2;
        assert!(!merge_element(&mut current, other, (150, 150), (150, 150)));
        assert!(current.element.is_none());
    }

    #[test]
    fn an_element_of_an_older_point_is_not_shown() {
        let mut current = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: None,
            point: (150, 150),
        };

        // The mouse has moved on since the element was found.
        assert!(!merge_element(
            &mut current,
            element(100, 100, 300, 200),
            (150, 150),
            (160, 160)
        ));
        assert!(current.element.is_none());
    }

    #[test]
    fn an_element_of_the_current_window_is_shown() {
        let mut current = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: None,
            point: (150, 150),
        };

        assert!(merge_element(
            &mut current,
            element(100, 100, 300, 200),
            (150, 150),
            (150, 150)
        ));
        assert!(current.element.is_some());
    }

    #[test]
    fn a_click_adopts_the_element_and_not_the_window() {
        let suggestion = Suggestion {
            window: Some(window(1, 0, 0, 800, 600)),
            element: Some(element(100, 100, 300, 200)),
            point: (150, 150),
        };

        assert_eq!(
            resolve_target(&suggestion, (150, 150)),
            Some(rect(100, 100, 300, 200))
        );
        // A click outside of the element falls back to the window.
        assert_eq!(
            resolve_target(&suggestion, (500, 500)),
            Some(rect(0, 0, 800, 600))
        );
        // A click outside of everything adopts nothing.
        assert_eq!(resolve_target(&suggestion, (900, 900)), None);
    }

    #[test]
    fn the_recognised_element_is_not_dimmed() {
        // The veil is the whole screen, the element is a hole in it.
        let screen = crate::ui::cropper::CropRegion {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 800,
        };
        let hole = crate::ui::cropper::CropRegion {
            left: 100,
            top: 100,
            right: 300,
            bottom: 200,
        };

        let pieces = subtract(screen, hole);
        // Above, below, left and right of the hole.
        assert_eq!(pieces.len(), 4);

        let covered: i64 = pieces
            .iter()
            .map(|piece| (piece.width() as i64) * (piece.height() as i64))
            .sum();
        let total = (screen.width() as i64) * (screen.height() as i64);
        let hole_area = (hole.width() as i64) * (hole.height() as i64);
        assert_eq!(covered, total - hole_area);
    }

    #[test]
    fn a_rectangle_without_a_hole_stays_as_it_is() {
        let screen = crate::ui::cropper::CropRegion {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
        };
        let hole = crate::ui::cropper::CropRegion {
            left: 200,
            top: 200,
            right: 300,
            bottom: 300,
        };
        assert_eq!(subtract(screen, hole), vec![screen]);
    }
}

/// The names of the files and the hotkeys.
mod naming {
    use crate::save::{save_dir_for, timestamp_name, unique_path};
    use crate::ui::cropper::{button_at, handle_at, CropRegion, Handle, ToolButton};
    use crate::win::registry::{format_hotkey, key_name, MOD_ALT, MOD_SHIFT};

    #[test]
    fn a_file_name_gets_a_number_when_it_exists() {
        let directory = std::env::temp_dir().join("snapall-v2-unique-test");
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("the directory could not be created");

        let first = unique_path(&directory, "shot", "jpg");
        assert_eq!(first.file_name().unwrap(), "shot.jpg");

        std::fs::write(&first, b"x").expect("the file could not be written");
        let second = unique_path(&directory, "shot", "jpg");
        assert_eq!(second.file_name().unwrap(), "shot_1.jpg");

        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_process_name_becomes_a_folder() {
        let directory = save_dir_for("E:\\Screenshots\\snapall", "notepad", true);
        assert_eq!(directory.to_string_lossy(), "E:\\Screenshots\\snapall\\notepad");

        // Without the folder, the name is not used.
        let directory = save_dir_for("E:\\Screenshots\\snapall", "notepad", false);
        assert_eq!(directory.to_string_lossy(), "E:\\Screenshots\\snapall");

        // An unknown process is not a folder either.
        let directory = save_dir_for("E:\\Screenshots\\snapall", "unknown", true);
        assert_eq!(directory.to_string_lossy(), "E:\\Screenshots\\snapall");
    }

    #[test]
    fn the_file_name_has_the_time_in_it() {
        let name = timestamp_name();
        assert_eq!(name.len(), "2026-12-13_16-25-51".len());
        assert!(name.contains('_'));
    }

    #[test]
    fn a_hotkey_is_shown_with_its_modifiers() {
        assert_eq!(format_hotkey((MOD_ALT | MOD_SHIFT, u32::from(b'F'))), "Alt+Shift+F");
        assert_eq!(format_hotkey((0, 0x2C)), "PrintScreen");
        assert_eq!(format_hotkey((0, 0)), "未设置");
    }

    #[test]
    fn the_name_of_a_key_does_not_depend_on_the_layout() {
        assert_eq!(key_name(u32::from(b'F')), "F");
        assert_eq!(key_name(0x2C), "PrintScreen");
        assert_eq!(key_name(0x78), "F9");
        assert_eq!(key_name(0x20), "Space");
    }

    #[test]
    fn the_handles_have_the_priority_over_the_toolbar() {
        let selection = CropRegion {
            left: 100,
            top: 100,
            right: 200,
            bottom: 200,
        };

        // The corner of the selection.
        assert_eq!(handle_at(Some(selection), (100, 100)), Some(Handle::TopLeft));
        // The middle of an edge.
        assert_eq!(handle_at(Some(selection), (150, 100)), Some(Handle::Top));
        // Somewhere else there is no handle.
        assert_eq!(handle_at(Some(selection), (150, 150)), None);
        assert_eq!(handle_at(None, (150, 150)), None);
    }

    #[test]
    fn the_toolbar_buttons_are_found() {
        let toolbar = CropRegion {
            left: 210,
            top: 210,
            right: 582,
            bottom: 262,
        };

        // The first button.
        assert_eq!(
            button_at(toolbar, (220, 220)),
            Some(ToolButton::Color),
            "the first button is the colour"
        );
        // The last button.
        assert_eq!(
            button_at(toolbar, (560, 240)),
            Some(ToolButton::Cancel),
            "the last button is cancel"
        );
        // Outside of the toolbar there is no button.
        assert_eq!(button_at(toolbar, (100, 100)), None);
    }
}

/// The tray menu.
mod tray_menu {
    use crate::win::agent::tray_menu_entries;
    use crate::win::registry::Settings;

    #[test]
    fn the_menu_has_every_entry() {
        let entries = tray_menu_entries(&Settings::default());

        assert_eq!(entries.len(), 5);
        let texts: Vec<&str> = entries.iter().map(|(_, text)| text.as_str()).collect();

        assert!(texts[0].starts_with("区域截图"), "{:?}", texts[0]);
        assert!(texts[1].starts_with("活动窗口截图"), "{:?}", texts[1]);
        assert_eq!(texts[2], "整屏截图");
        assert_eq!(texts[3], "设置...");
        assert_eq!(texts[4], "退出");
    }

    #[test]
    fn the_hotkeys_are_shown_behind_the_entries() {
        let entries = tray_menu_entries(&Settings::default());

        // The default hotkeys: Alt+Shift+F and Print Screen.
        assert!(entries[0].1.ends_with("Alt+Shift+F"), "{:?}", entries[0].1);
        assert!(entries[1].1.ends_with("PrintScreen"), "{:?}", entries[1].1);
    }
}

/// The thumbnail that shows up after a screenshot.
mod thumbnail {
    use crate::image::BgraImage;
    use crate::win::effects::{show_save_thumbnail, toast_is_visible};
    use windows::Win32::Foundation::RECT;

    #[test]
    fn the_thumbnail_disappears_again() {
        let image = BgraImage::new(64, 48);
        let rect = RECT {
            left: 0,
            top: 0,
            right: 64,
            bottom: 48,
        };

        show_save_thumbnail(&image, rect).expect("the thumbnail could not be shown");

        // It shows up ...
        let mut appeared = false;
        for _ in 0..30 {
            if toast_is_visible() {
                appeared = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(appeared, "the thumbnail did not appear");

        // ... and it goes away again.
        for _ in 0..60 {
            if !toast_is_visible() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the thumbnail did not disappear");
    }
}

/// The element recognition.
mod element_picking {
    use crate::pick::element::pick_element;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, WNDCLASSW, WS_CHILD, WS_OVERLAPPED, WS_POPUP, WS_VISIBLE,
    };
    use windows::Win32::Foundation::RECT;

    unsafe extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// A window with a big static text in it.
    ///
    /// The static text is the kind of element the recognition offers: it is
    /// big enough and it is not one of the small control types.
    fn window_with_a_label() -> Option<(isize, RECT, (i32, i32))> {
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok()?;
        let instance = HINSTANCE(module.0);

        let class = crate::win::class::register(
            "SnapAllV2ElementTestWindow",
            WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                ..Default::default()
            },
        )
        .ok()?;

        let parent = unsafe {
            CreateWindowExW(
                Default::default(),
                class.name(),
                PCWSTR::null(),
                WS_OVERLAPPED | WS_VISIBLE,
                0,
                0,
                400,
                300,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;

        let static_class: Vec<u16> = "STATIC".encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(static_class.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE,
                20,
                20,
                300,
                200,
                Some(parent),
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;

        let host = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        };
        Some((parent.0 as isize, host, (170, 120)))
    }

    #[test]
    fn the_content_area_of_a_window_is_found() {
        let Some((hwnd, host, point)) = window_with_a_label() else {
            panic!("the test window could not be created");
        };

        // The window may need a moment before it is on the screen, so the
        // pick is repeated for a while.
        let mut element = None;
        for _ in 0..40 {
            element = pick_element(hwnd, point, host);
            if element.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            element.is_some(),
            "the content area of the window was not found"
        );

        let element = element.unwrap();
        // The content of an ordinary application is the window without its
        // title bar: it is smaller than the window and inside it.
        assert!(
            element.rect.left >= host.left && element.rect.top >= host.top,
            "the content area is outside of the window: {:?}",
            element.rect
        );
        assert!(
            element.rect.right <= host.right && element.rect.bottom <= host.bottom,
            "the content area reaches out of the window: {:?}",
            element.rect
        );
        assert!(
            element.rect.bottom - element.rect.top < host.bottom - host.top,
            "the title bar is still part of the content area: {:?}",
            element.rect
        );
        assert_eq!(element.kind, "内容区域");
    }

    /// A window without a title bar, with a big static text in it.
    fn window_without_a_title_bar() -> Option<(isize, RECT, (i32, i32))> {
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok()?;
        let instance = HINSTANCE(module.0);

        let class = crate::win::class::register(
            "SnapAllV2ElementTestBorderlessWindow",
            WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                ..Default::default()
            },
        )
        .ok()?;

        let parent = unsafe {
            CreateWindowExW(
                Default::default(),
                class.name(),
                PCWSTR::null(),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                400,
                300,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;

        let static_class: Vec<u16> = "STATIC".encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(static_class.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE,
                20,
                20,
                300,
                200,
                Some(parent),
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;

        let host = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        };
        Some((parent.0 as isize, host, (170, 120)))
    }

    #[test]
    fn a_window_without_a_title_bar_gives_the_whole_window() {
        let Some((hwnd, host, point)) = window_without_a_title_bar() else {
            panic!("the test window could not be created");
        };

        // A window without a title bar has no frame around its content, so
        // there is nothing to pick inside it: the window itself is the answer.
        for _ in 0..40 {
            if pick_element(hwnd, point, host).is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("an element was picked inside a window without a title bar");
    }
}

/// The background picker.
mod picker {
    use crate::pick::Picker;

    #[test]
    fn the_picker_finds_a_window_in_the_background() {
        // The picker skips the windows of its own process, so it needs a
        // window of another application.
        let windows = crate::pick::window::list_windows();
        if windows.is_empty() {
            // There is no other application on the screen.
            return;
        }
        let target = &windows[0];
        let point = (
            (target.rect.left + target.rect.right) / 2,
            (target.rect.top + target.rect.bottom) / 2,
        );

        // The direct call has to work, otherwise the test is meaningless.
        let direct = crate::pick::window::pick_window(point);
        assert!(
            direct.is_some(),
            "the window under the point was not found directly either"
        );

        let mut picker = Picker::start();
        picker.request(point);

        let mut found = None;
        for _ in 0..60 {
            if let Some(result) = picker.try_next() {
                found = Some(result);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let found = found.expect("the picker did not find anything");
        assert_eq!(
            found.hwnd(),
            target.hwnd,
            "the picker found another window"
        );
    }
}

/// The settings.
mod settings {
    use crate::win::registry::Settings;

    #[test]
    fn the_title_bar_is_left_out_by_default() {
        // The window capture leaves the title bar and the frame out unless
        // the user says otherwise.
        assert!(Settings::default().exclude_frame);
    }

    #[test]
    fn the_settings_have_the_usual_defaults() {
        let settings = Settings::default();
        assert_eq!(settings.save_root, r"E:\Screenshots\snapall");
        assert_eq!(settings.jpeg_quality, 85);
        assert_eq!(settings.mark_color, 0x0000_00FF);
        assert_eq!(settings.region_mods, 0x0001 | 0x0004);
        assert_eq!(settings.region_vk, u32::from(b'F'));
        assert_eq!(settings.active_vk, 0x2C);
        assert!(settings.use_process_folder);
        assert!(settings.elevate);
        assert!(settings.auto_copy_on_save);
        // The sound is off by default.
        assert!(!settings.play_sound);
    }
}

/// The capture of a window.
mod window_capture {
    use crate::capture::window::capture_window;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, WNDCLASSW, WS_CAPTION, WS_OVERLAPPED, WS_VISIBLE,
    };

    unsafe extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// A window with a title bar, like every normal window.
    fn window_with_a_title_bar() -> Option<isize> {
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok()?;
        let instance = HINSTANCE(module.0);

        let class = crate::win::class::register(
            "SnapAllV2FrameTestWindow",
            WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                ..Default::default()
            },
        )
        .ok()?;

        let window = unsafe {
            CreateWindowExW(
                Default::default(),
                class.name(),
                PCWSTR::null(),
                WS_OVERLAPPED | WS_CAPTION | WS_VISIBLE,
                0,
                0,
                400,
                300,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;

        Some(window.0 as isize)
    }

    #[test]
    fn the_capture_can_leave_the_title_bar_out() {
        let Some(hwnd) = window_with_a_title_bar() else {
            panic!("the test window could not be created");
        };

        let with_frame = capture_window(hwnd, false).expect("the window was not captured");
        let without_frame = capture_window(hwnd, true).expect("the window was not captured");

        // Without the title bar and the frame the picture is smaller.
        assert!(
            without_frame.image.width < with_frame.image.width
                && without_frame.image.height < with_frame.image.height,
            "with frame: {}x{}, without frame: {}x{}",
            with_frame.image.width,
            with_frame.image.height,
            without_frame.image.width,
            without_frame.image.height
        );

        // The picture is exactly the region that was asked for: the visible
        // frame of the window, or its client area.
        let frame = crate::win::window::window_bounds(crate::capture::to_hwnd(hwnd))
            .expect("the window has no frame");
        let client = crate::win::window::client_bounds(crate::capture::to_hwnd(hwnd))
            .expect("the window has no client area");
        assert_eq!(
            with_frame.image.width as i32,
            frame.right - frame.left,
            "the picture with the frame is not the size of the frame"
        );
        assert_eq!(
            with_frame.image.height as i32,
            frame.bottom - frame.top,
            "the picture with the frame is not the size of the frame"
        );
        assert_eq!(
            without_frame.image.width as i32,
            client.right - client.left,
            "the picture without the frame is not the size of the client area"
        );
        assert_eq!(
            without_frame.image.height as i32,
            client.bottom - client.top,
            "the picture without the frame is not the size of the client area"
        );

        // And the picture starts where the region starts.
        assert_eq!(with_frame.origin_x, frame.left);
        assert_eq!(with_frame.origin_y, frame.top);
        assert_eq!(without_frame.origin_x, client.left);
        assert_eq!(without_frame.origin_y, client.top);
    }
}
