//! The region cropper overlay.
//!
//! The cropper is a borderless, always-on-top window that covers the whole
//! virtual desktop and shows the captured screen underneath a translucent
//! black veil. The user drags a selection rectangle, optionally annotates it
//! with arrows and rectangles, and then saves or copies the result.
//!
//! # Coordinates
//!
//! The whole module works in **capture-local device pixels**. The overlay
//! window is moved and resized so that its client area covers exactly the
//! captured screen; because the background image is painted with
//! `ObjectFit::Fill`, it then lands on the very same device pixels, one
//! texture texel per screen pixel. GPUI reports mouse positions in *logical*
//! pixels, so they are scaled by [`Cropper::pixels_per_logical`] on the way
//! in, and every painted coordinate is scaled back on the way out.

use crate::capture::CapturedScreen;
use crate::image::BgraImage;
use crate::marks::{Mark, MarkKind};
use crate::pipeline::publish_image;
use crate::win::clipboard::copy_bgra_to_clipboard;
use crate::win::registry::Settings;
use anyhow::Result;
use gpui::{
    App, AppContext, Bounds, Context, Corners, Edges, FocusHandle, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Pixels, Point, Render, Styled, StyledImage, TaskExt, Window,
    WindowBounds, WindowKind, WindowOptions, div, px,
};
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, GWL_STYLE, HWND_TOPMOST,
    SWP_FRAMECHANGED, SWP_SHOWWINDOW, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_POPUP,
};

/// A rectangle in capture-local device pixels.
///
/// The right and bottom edges are exclusive, so that `right - left` is the
/// width of the rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRegion {
    /// Left edge.
    pub left: i32,
    /// Top edge.
    pub top: i32,
    /// Right edge (exclusive).
    pub right: i32,
    /// Bottom edge (exclusive).
    pub bottom: i32,
}

impl CropRegion {
    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    /// Whether the point lies inside the rectangle.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// The same region as a Win32 `RECT`.
    pub fn to_rect(self) -> RECT {
        RECT {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }
}

/// The toolbar buttons, in the order the original draws them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolButton {
    Color,
    Arrow,
    Rect,
    Undo,
    Redo,
    Save,
    Copy,
    Float,
    Cancel,
}

/// All nine buttons, in drawing order.
pub const BUTTONS: [ToolButton; 9] = [
    ToolButton::Color,
    ToolButton::Arrow,
    ToolButton::Rect,
    ToolButton::Undo,
    ToolButton::Redo,
    ToolButton::Save,
    ToolButton::Copy,
    ToolButton::Float,
    ToolButton::Cancel,
];

/// Side length of a toolbar button, in device pixels.
const BTN_SIZE: i32 = 36;
/// Gap between two toolbar buttons, in device pixels.
const BTN_GAP: i32 = 4;
/// Padding between the toolbar panel edge and its buttons.
const TB_PAD: i32 = 8;
/// Gap between the selection and the toolbar when the toolbar follows it.
const TB_GAP: i32 = 10;

/// The radius within which a resize handle is picked up, in device pixels.
const HANDLE_HIT: i32 = 7;
/// Half the side length of a corner handle, in device pixels.
const CORNER_HALF: i32 = 5;
/// Half the side length of an edge handle, in device pixels.
const EDGE_HALF: i32 = 4;

/// The eight resize handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

/// The annotation tool that is currently active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Selecting and moving the selection rectangle.
    Select,
    /// Drawing an arrow.
    Arrow,
    /// Drawing a rectangle.
    Rect,
}

/// What the mouse is currently doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    /// Nothing is being dragged.
    None,
    /// Drawing a brand new selection.
    NewSelection,
    /// Moving the whole selection.
    MoveSelection,
    /// Dragging a resize handle.
    Resize(Handle),
    /// Drawing an arrow or a rectangle annotation.
    Annotate,
}

/// The state that a drag operation needs.
#[derive(Clone, Copy, Debug)]
struct DragState {
    mode: DragMode,
    /// Where the mouse was when the drag started.
    origin: (i32, i32),
    /// The selection when the drag started.
    start_rect: CropRegion,
}

/// A snapshot of the undoable state.
#[derive(Clone, Debug)]
struct Snapshot {
    region: Option<CropRegion>,
    marks: Vec<Mark>,
}

/// The cropper's state.
pub struct Cropper {
    /// The captured screen, in device pixels.
    capture: Arc<CapturedScreen>,
    /// The name of the process that had the focus when the capture was taken.
    process_name: String,
    /// The current settings.
    settings: Settings,
    /// The capture as a GPU texture, uploaded once.
    texture: Arc<gpui::RenderImage>,
    /// The current selection, in capture-local device pixels.
    region: Option<CropRegion>,
    /// The annotations drawn on top of the selection.
    marks: Vec<Mark>,
    /// The annotation being drawn right now.
    preview: Option<Mark>,
    /// The undo history.
    history: Vec<Snapshot>,
    /// The position in the undo history that the current state occupies.
    history_index: usize,
    /// The active tool.
    tool: Tool,
    /// The ongoing drag.
    drag: DragState,
    /// The toolbar button the mouse hovers over.
    hover: Option<ToolButton>,
    /// The keyboard focus, needed for the keyboard shortcuts.
    focus: FocusHandle,
    /// The colour the user picked in the colour dialog, once it is there.
    color_pick: Option<std::sync::mpsc::Receiver<Option<u32>>>,
    /// The number of frames rendered so far; the window is positioned on the
    /// first one.
    frame: u32,
    /// Whether the window has been moved onto the captured screen and now
    /// covers it exactly. Until then the mouse coordinates cannot be mapped
    /// onto the capture.
    ready: bool,
}

/// Opens the cropper over the given capture.
pub fn open(cx: &mut App, capture: CapturedScreen, process_name: String) {
    let settings = Settings::load();
    let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::from_elem(
        image::Frame::new(to_gpu_image(&capture.image)),
        1,
    )));


    let cropper = Cropper {
        capture: Arc::new(capture),
        process_name,
        settings,
        texture,
        region: None,
        marks: Vec::new(),
        preview: None,
        history: Vec::new(),
        history_index: 0,
        tool: Tool::Select,
        drag: DragState {
            mode: DragMode::None,
            origin: (0, 0),
            start_rect: CropRegion {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
        },
        hover: None,
        focus: cx.focus_handle(),
        color_pick: None,
        frame: 0,
        ready: false,
    };

    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: gpui::point(px(0.0), px(0.0)),
                size: gpui::size(px(800.0), px(600.0)),
            })),
            kind: WindowKind::PopUp,
            focus: true,
            ..Default::default()
        },
        move |_window, cx| {
            let focus = cx.focus_handle();
            let mut cropper = cropper;
            cropper.focus = focus;
            cx.new(|_| cropper)
        },
    )
    .detach_and_log_err(cx);
}

/// Converts the capture to the image the `image` crate expects.
///
/// The capture is stored BGRA, and GPUI's atlas uploads polychrome images as
/// `DXGI_FORMAT_B8G8R8A8_UNORM`, so the byte order stays as it is.
fn to_gpu_image(image: &BgraImage) -> image::RgbaImage {
    // `RgbaImage::from_raw` does not validate the channel order.
    image::RgbaImage::from_raw(image.width, image.height, image.data.clone())
        .expect("the capture has the right size")
}

impl Cropper {
    /// The size of the captured screen, in device pixels.
    fn capture_size(&self) -> (i32, i32) {
        (
            self.capture.image.width as i32,
            self.capture.image.height as i32,
        )
    }

    /// How many device pixels one logical pixel covers.
    ///
    /// The background image is stretched over the whole window, so this is
    /// the ratio between the capture and the window, which stays correct even
    /// when the window spans monitors with different scale factors.
    fn pixels_per_logical(&self, window: &Window) -> f32 {
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        if width <= 0.0 {
            return 1.0;
        }
        self.capture_size().0 as f32 / width
    }

    /// The position of a mouse event, in capture-local device pixels.
    fn device_point(&self, window: &Window, position: Point<Pixels>) -> (i32, i32) {
        let scale = self.pixels_per_logical(window);
        (
            (f32::from(position.x) * scale).round() as i32,
            (f32::from(position.y) * scale).round() as i32,
        )
    }

    /// Pushes the current state onto the undo history.
    fn push_history(&mut self) {
        // The history holds the states; `history_index` points at the current
        // one. Everything after it is dropped, the same way the original's
        // history does.
        self.history.truncate(self.history_index + 1);
        self.history.push(Snapshot {
            region: self.region,
            marks: self.marks.clone(),
        });
        self.history_index = self.history.len() - 1;
    }

    fn can_undo(&self) -> bool {
        self.history_index > 0
    }

    fn can_redo(&self) -> bool {
        self.history_index + 1 < self.history.len()
    }

    /// Restores the state at `index` in the undo history.
    fn restore(&mut self, index: usize) {
        let Some(snapshot) = self.history.get(index) else {
            return;
        };
        self.region = snapshot.region;
        self.marks = snapshot.marks.clone();
        self.history_index = index;
    }

    fn undo(&mut self) {
        if self.can_undo() {
            self.restore(self.history_index - 1);
            }
    }

    fn redo(&mut self) {
        if self.can_redo() {
            self.restore(self.history_index + 1);
        }
    }

    /// The selection, or the whole capture when nothing is selected yet.
    fn effective_region(&self) -> CropRegion {
        self.region.unwrap_or(CropRegion {
            left: 0,
            top: 0,
            right: self.capture_size().0,
            bottom: self.capture_size().1,
        })
    }

    /// Applies a resize of the selection to `current`.
    fn resize_region(start: CropRegion, handle: Handle, current: (i32, i32)) -> CropRegion {
        let mut region = start;
        match handle {
            Handle::TopLeft => {
                region.left = current.0;
                region.top = current.1;
            }
            Handle::Top => region.top = current.1,
            Handle::TopRight => {
                region.right = current.0;
                region.top = current.1;
            }
            Handle::Right => region.right = current.0,
            Handle::BottomRight => {
                region.right = current.0;
                region.bottom = current.1;
            }
            Handle::Bottom => region.bottom = current.1,
            Handle::BottomLeft => {
                region.left = current.0;
                region.bottom = current.1;
            }
            Handle::Left => region.left = current.0,
        }
        region
    }

    /// The anchor point of a handle, in capture-local device pixels.
    fn handle_anchor(&self, region: &CropRegion, handle: Handle) -> (i32, i32) {
        let cx = (region.left + region.right) / 2;
        let cy = (region.top + region.bottom) / 2;
        match handle {
            Handle::TopLeft => (region.left, region.top),
            Handle::Top => (cx, region.top),
            Handle::TopRight => (region.right, region.top),
            Handle::Right => (region.right, cy),
            Handle::BottomRight => (region.right, region.bottom),
            Handle::Bottom => (cx, region.bottom),
            Handle::BottomLeft => (region.left, region.bottom),
            Handle::Left => (region.left, cy),
        }
    }

    /// Finds the handle under the given device-pixel point.
    fn hit_handle(&self, point: (i32, i32)) -> Option<Handle> {
        let region = self.region?;
        if self.tool != Tool::Select {
            return None;
        }
        // The corners are tested first, so that a narrow selection does not
        // pick the edge handles by mistake.
        for handle in [
            Handle::TopLeft,
            Handle::TopRight,
            Handle::BottomRight,
            Handle::BottomLeft,
        ] {
            let anchor = self.handle_anchor(&region, handle);
            if (point.0 - anchor.0).abs() <= HANDLE_HIT && (point.1 - anchor.1).abs() <= HANDLE_HIT {
                return Some(handle);
            }
        }
        for handle in [Handle::Top, Handle::Right, Handle::Bottom, Handle::Left] {
            let anchor = self.handle_anchor(&region, handle);
            if (point.0 - anchor.0).abs() <= HANDLE_HIT && (point.1 - anchor.1).abs() <= HANDLE_HIT {
                return Some(handle);
            }
        }
        None
    }

    /// The panel rectangle of the toolbar, in capture-local device pixels.
    fn toolbar_rect(&self) -> CropRegion {
        let (width, height) = self.capture_size();
        let tb_width =
            TB_PAD * 2 + BUTTONS.len() as i32 * BTN_SIZE + (BUTTONS.len() as i32 - 1) * BTN_GAP;
        let tb_height = TB_PAD * 2 + BTN_SIZE;

        let Some(region) = self.region else {
            // Before a selection is made the toolbar sits in the corner.
            let x = width - 16 - tb_width;
            let y = height - 16 - tb_height;
            return CropRegion {
                left: x,
                top: y,
                right: x + tb_width,
                bottom: y + tb_height,
            };
        };

        let candidates = [
            CropRegion {
                left: region.right + TB_GAP,
                top: region.bottom + TB_GAP,
                right: region.right + TB_GAP + tb_width,
                bottom: region.bottom + TB_GAP + tb_height,
            },
            CropRegion {
                left: region.right - tb_width,
                top: region.bottom + TB_GAP,
                right: region.right,
                bottom: region.bottom + TB_GAP + tb_height,
            },
            CropRegion {
                left: region.right + TB_GAP,
                top: region.bottom - tb_height,
                right: region.right + TB_GAP + tb_width,
                bottom: region.bottom,
            },
        ];

        for candidate in candidates {
            if candidate.left >= 0
                && candidate.top >= 0
                && candidate.right <= width
                && candidate.bottom <= height
            {
                return candidate;
            }
        }

        // Fall back to the bottom-right corner; the handle hit test takes
        // priority over the toolbar anyway.
        let x = (width - tb_width).max(0);
        let y = (height - tb_height).max(0);
        CropRegion {
            left: x,
            top: y,
            right: x + tb_width,
            bottom: y + tb_height,
        }
    }

    /// The rectangle of a toolbar button, in capture-local device pixels.
    fn button_rect(&self, index: usize) -> CropRegion {
        let panel = self.toolbar_rect();
        let x = panel.left + TB_PAD + index as i32 * (BTN_SIZE + BTN_GAP);
        let y = panel.top + TB_PAD;
        CropRegion {
            left: x,
            top: y,
            right: x + BTN_SIZE,
            bottom: y + BTN_SIZE,
        }
    }

    /// The toolbar button under the given device-pixel point.
    fn hit_button(&self, point: (i32, i32)) -> Option<ToolButton> {
        for (index, button) in BUTTONS.iter().enumerate() {
            if self.button_rect(index).contains(point.0, point.1) {
                return Some(*button);
            }
        }
        None
    }

    /// Renders the selection with the annotations on top.
    fn render_selection(&self) -> Result<BgraImage> {
        let region = self.effective_region();
        crate::pipeline::render_region(&self.capture, region.to_rect(), &self.marks)
    }

    /// Saves the current selection to disk and to the clipboard.
    fn save(&mut self, window: &mut Window) {
        let region = self.effective_region();
        if region.is_empty() {
            return;
        }

        let image = match self.render_selection() {
            Ok(image) => image,
            Err(error) => {
                eprintln!("[snapall] the region could not be rendered: {error}");
                return;
            }
        };

        let screen_rect = RECT {
            left: self.capture.origin_x + region.left,
            top: self.capture.origin_y + region.top,
            right: self.capture.origin_x + region.right,
            bottom: self.capture.origin_y + region.bottom,
        };

        match publish_image(&image, &self.process_name, &self.settings, screen_rect) {
            Ok(path) => eprintln!("[snapall] saved {}", path.display()),
            Err(error) => eprintln!("[snapall] the screenshot could not be saved: {error}"),
        }

        window.remove_window();
    }

    /// Copies the current selection to the clipboard without saving it.
    fn copy(&mut self, window: &mut Window) {
        let region = self.effective_region();
        if region.is_empty() {
            return;
        }

        let image = match self.render_selection() {
            Ok(image) => image,
            Err(error) => {
                eprintln!("[snapall] the region could not be rendered: {error}");
                return;
            }
        };

        if let Err(error) = copy_bgra_to_clipboard(&image) {
            eprintln!("[snapall] the region could not be copied to the clipboard: {error}");
        }

        window.remove_window();
    }

    /// Shows the selection in the floating reference window.
    fn float(&mut self, window: &mut Window) {
        let region = self.effective_region();
        if region.is_empty() {
            return;
        }

        let image = match self.render_selection() {
            Ok(image) => image,
            Err(error) => {
                eprintln!("[snapall] the region could not be rendered: {error}");
                return;
            }
        };

        crate::ui::floating::show(image, self.process_name.clone());
        window.remove_window();
    }

    /// Handles a mouse press.
    fn on_mouse_down(&mut self, position: Point<Pixels>, window: &mut Window) {
        if !self.ready {
            return;
        }
        let point = self.device_point(window, position);

        // The resize handles take priority over the toolbar buttons, because
        // the toolbar can end up covering a corner of the selection.
        if let Some(handle) = self.hit_handle(point) {
            self.drag = DragState {
                mode: DragMode::Resize(handle),
                origin: point,
                start_rect: self.region.unwrap_or(CropRegion {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                }),
            };
            return;
        }

        if let Some(button) = self.hit_button(point) {
            self.activate(button, window);
            return;
        }

        match self.tool {
            Tool::Arrow | Tool::Rect => {
                self.drag = DragState {
                    mode: DragMode::Annotate,
                    origin: point,
                    start_rect: CropRegion {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    },
                };
                let kind = if self.tool == Tool::Arrow {
                    MarkKind::Arrow
                } else {
                    MarkKind::Rect
                };
                self.preview = Some(Mark {
                    kind,
                    a: (point.0 as f32, point.1 as f32),
                    b: (point.0 as f32, point.1 as f32),
                    color: self.settings.mark_color,
                });
            }
            Tool::Select => {
                // A press inside the selection moves it; a press outside starts
                // a new selection.
                let inside = self.region.is_some_and(|r| r.contains(point.0, point.1));
                if inside {
                    self.drag = DragState {
                        mode: DragMode::MoveSelection,
                        origin: point,
                        start_rect: self.region.unwrap(),
                    };
                } else {
                    self.drag = DragState {
                        mode: DragMode::NewSelection,
                        origin: point,
                        start_rect: CropRegion {
                            left: 0,
                            top: 0,
                            right: 0,
                            bottom: 0,
                        },
                    };
                    self.region = Some(CropRegion {
                        left: point.0,
                        top: point.1,
                        right: point.0,
                        bottom: point.1,
                    });
                }
            }
        }
    }

    /// Handles the mouse being moved.
    fn on_mouse_move(&mut self, position: Point<Pixels>, window: &mut Window) {
        if !self.ready {
            return;
        }
        let point = self.device_point(window, position);

        self.hover = self.hit_button(point);

        match self.drag.mode {
            DragMode::None => {}
            DragMode::NewSelection => {
                let origin = self.drag.origin;
                self.region = Some(CropRegion {
                    left: origin.0.min(point.0),
                    top: origin.1.min(point.1),
                    right: origin.0.max(point.0),
                    bottom: origin.1.max(point.1),
                });
            }
            DragMode::MoveSelection => {
                let dx = point.0 - self.drag.origin.0;
                let dy = point.1 - self.drag.origin.1;
                let start = self.drag.start_rect;
                self.region = Some(CropRegion {
                    left: start.left + dx,
                    top: start.top + dy,
                    right: start.right + dx,
                    bottom: start.bottom + dy,
                });
            }
            DragMode::Resize(handle) => {
                let start = self.drag.start_rect;
                self.region = Some(Self::resize_region(start, handle, point));
            }
            DragMode::Annotate => {
                if let Some(preview) = self.preview.as_mut() {
                    preview.b = (point.0 as f32, point.1 as f32);
                }
            }
        }
    }

    /// Handles the mouse being released.
    fn on_mouse_up(&mut self) {
        match self.drag.mode {
            DragMode::Annotate => {
                if let Some(preview) = self.preview.take() {
                    // A click without a drag does not create a mark.
                    if (preview.a.0 - preview.b.0).abs() >= 1.0
                        || (preview.a.1 - preview.b.1).abs() >= 1.0
                    {
                        self.marks.push(preview);
                        self.push_history();
                    }
                }
            }
            DragMode::NewSelection | DragMode::MoveSelection | DragMode::Resize(_) => {
                if let Some(region) = self.region {
                    if region.is_empty() {
                        self.region = None;
                    } else {
                        self.push_history();
                    }
                }
            }
            DragMode::None => {}
        }

        self.drag.mode = DragMode::None;
    }

    /// Runs the action of a toolbar button.
    fn activate(&mut self, button: ToolButton, window: &mut Window) {
        match button {
            ToolButton::Color => {
                // The colour picker blocks until it is closed, so it runs on
                // its own thread and hands the result back over a channel.
                if self.color_pick.is_none() {
                    let (sender, receiver) = std::sync::mpsc::channel();
                    self.color_pick = Some(receiver);
                    let current = self.settings.mark_color;
                    // The picker belongs to the cropper, so that it opens in
                    // front of it instead of behind it.
                    let owner = window_handle(window);
                    std::thread::spawn(move || {
                        let owner = owner
                            .map(|hwnd| HWND(hwnd as *mut core::ffi::c_void))
                            .unwrap_or(HWND(std::ptr::null_mut()));
                        let _ = sender.send(crate::ui::settings::pick_color(owner, current));
                    });
                }
            }
            ToolButton::Arrow => self.tool = Tool::Arrow,
            ToolButton::Rect => self.tool = Tool::Rect,
            ToolButton::Undo => self.undo(),
            ToolButton::Redo => self.redo(),
            ToolButton::Save => self.save(window),
            ToolButton::Copy => self.copy(window),
            ToolButton::Float => self.float(window),
            ToolButton::Cancel => window.remove_window(),
        }
    }

    /// Handles a key press.
    fn on_key_down(&mut self, key: &gpui::Keystroke, window: &mut Window) {
        if !self.ready {
            return;
        }
        let control = key.modifiers.control;
        match key.key.as_str() {
            "escape" => {
                // The first escape cancels the current selection, the second
                // one closes the cropper. The annotations are kept: they are
                // in absolute screen coordinates, and cancelling the
                // selection is a step that can be undone.
                if self.region.is_some() {
                    self.region = None;
                    self.tool = Tool::Select;
                    self.push_history();
                } else {
                    window.remove_window();
                }
            }
            "z" if control && key.modifiers.shift => self.redo(),
            "z" if control => self.undo(),
            "y" if control => self.redo(),
            "c" if control => self.copy(window),
            "enter" => self.save(window),
            _ => {}
        }
    }
}

impl Render for Cropper {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frame += 1;

        // Take the colour the picker returned, if it has returned already.
        if let Some(receiver) = &self.color_pick {
            if let Ok(picked) = receiver.try_recv() {
                self.color_pick = None;
                if let Some(color) = picked {
                    self.settings.mark_color = color;
                    // The annotations that are already on the screen change
                    // with it, so that the colour on the screen is always the
                    // colour the next annotation gets.
                    for mark in &mut self.marks {
                        mark.color = color;
                    }
                    self.push_history();
                    if let Err(error) = self.settings.save() {
                        eprintln!("[snapall] warning: the settings could not be saved: {error}");
                    }
                }
            }
        }

        if self.frame == 1 {
            self.position_window(window);
            self.focus.focus(window, cx);
        }

        // The window only covers the capture exactly once it has been moved
        // there and the platform has resized it, which happens after the
        // first frame.
        let viewport = window.viewport_size();
        let scale = self.pixels_per_logical(window);
        let covers_capture = (f32::from(viewport.width) * scale
            - self.capture_size().0 as f32)
        .abs()
            < 1.0
            && (f32::from(viewport.height) * scale - self.capture_size().1 as f32).abs() < 1.0;
        self.ready = covers_capture;

        let texture = self.texture.clone();
        let focus = self.focus.clone();
        let entity = cx.entity();

        let region = self.region;
        let marks = self.marks.clone();
        let preview = self.preview;
        let toolbar = self.toolbar_rect();
        let hover = self.hover;
        let tool = self.tool;
        let show_handles = tool == Tool::Select
            && region.is_some()
            && self.drag.mode == DragMode::None;
        let hint = if region.is_some() {
            "拖动裁剪框四角改大小 · 拖动框内移动 · 工具栏跟着框走 · Ctrl+Z 撤销 · 双击裁剪框保存"
        } else {
            "拖动鼠标框选区域 · 双击裁剪框保存 · 工具栏可标注 · Ctrl+Z 撤销"
        };

        // The image and the overlay canvas have to cover the same area, so
        // both are positioned absolutely inside the root element.
        div()
            .id("snapall-cropper")
            .size_full()
            .relative()
            .track_focus(&focus)
            .on_mouse_down(MouseButton::Left, {
                let entity = entity.clone();
                move |event, window, cx| {
                    entity.update(cx, |this, cx| {
                        this.on_mouse_down(event.position, window);
                        cx.notify();
                    });
                }
            })
            .on_mouse_move({
                let entity = entity.clone();
                move |event, window, cx| {
                    entity.update(cx, |this, cx| {
                        this.on_mouse_move(event.position, window);
                        cx.notify();
                    });
                }
            })
            .on_mouse_up(MouseButton::Left, {
                let entity = entity.clone();
                move |_event, _window, cx| {
                    entity.update(cx, |this, cx| {
                        this.on_mouse_up();
                        cx.notify();
                    });
                }
            })
            .on_key_down({
                let entity = entity.clone();
                move |event, window, cx| {
                    entity.update(cx, |this, cx| {
                        this.on_key_down(&event.keystroke, window);
                        cx.notify();
                    });
                }
            })
            .child(
                gpui::img(gpui::ImageSource::Render(texture.clone()))
                    .object_fit(gpui::ObjectFit::Fill)
                    .absolute()
                    .size_full(),
            )
            .child(
                gpui::canvas(
                    |_bounds, _window, _cx| (),
                    move |_bounds, _v, window, _cx| {
                        paint_scene(
                            window,
                            region,
                            &marks,
                            preview,
                            toolbar,
                            show_handles,
                            hover,
                            scale,
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left(px(16.0 / scale))
                    .bottom(px(40.0 / scale))
                    .bg(gpui::rgba(0x141418e6))
                    .text_color(gpui::rgba(0xe1e1e8ff))
                    .text_size(px(14.0 / scale))
                    .child(hint),
            )
    }
}

impl Cropper {
    /// Positions the overlay window over the captured screen.
    ///
    /// The platform creates a captioned window, so the style is rewritten to a
    /// borderless popup and the window is then moved and resized to cover
    /// exactly the captured screen.
    fn position_window(&self, window: &mut Window) {
        let Some(hwnd) = window_handle(window) else {
            return;
        };

        let (left, top, width, height) = crate::capture::screen::virtual_screen_rect();

        // SAFETY: the window handle comes from the window that owns it, and
        // the style and position changes are plain Win32 calls.
        unsafe {
            SetWindowLongPtrW(
                HWND(hwnd as *mut core::ffi::c_void),
                GWL_STYLE,
                (WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN).0 as isize,
            );
            let _ = SetWindowPos(
                HWND(hwnd as *mut core::ffi::c_void),
                Some(HWND_TOPMOST),
                left,
                top,
                width,
                height,
                SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(HWND(hwnd as *mut core::ffi::c_void));
        }

        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(HWND(hwnd as *mut core::ffi::c_void), &mut client);
        }
    }
}

/// The raw window handle of a GPUI window.
fn window_handle(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // `Window` also has an inherent `window_handle` that returns the GPUI
    // handle, so the trait method is called explicitly here.
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as isize),
        _ => None,
    }
}

/// Paints the cropper's scene: the veil, the selection, the annotations and
/// the toolbar.
#[allow(clippy::too_many_arguments)]
fn paint_scene(
    window: &mut Window,
    region: Option<CropRegion>,
    marks: &[Mark],
    preview: Option<Mark>,
    toolbar: CropRegion,
    show_handles: bool,
    hover: Option<ToolButton>,
    scale: f32,
) {
    let to = |device: f32| px(device / scale);

    // The veil. The original dims the background by a factor of 145/255,
    // which is the same as painting black with an alpha of 110/255 over it.
    // The veil covers everything *except* the selection, so that the selected
    // area keeps its full brightness.
    let viewport = window.viewport_size();
    let (width, height) = (
        f32::from(viewport.width) * scale,
        f32::from(viewport.height) * scale,
    );

    let veil = gpui::rgba(0x0000006e);
    let bands: Vec<CropRegion> = match region {
        Some(region) if !region.is_empty() => vec![
            CropRegion {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: region.top,
            },
            CropRegion {
                left: 0,
                top: region.bottom,
                right: width as i32,
                bottom: height as i32,
            },
            CropRegion {
                left: 0,
                top: region.top,
                right: region.left,
                bottom: region.bottom,
            },
            CropRegion {
                left: region.right,
                top: region.top,
                right: width as i32,
                bottom: region.bottom,
            },
        ],
        _ => vec![CropRegion {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        }],
    };

    for band in bands {
        if band.is_empty() {
            continue;
        }
        window.paint_quad(gpui::PaintQuad {
            bounds: Bounds {
                origin: gpui::point(to(band.left as f32), to(band.top as f32)),
                size: gpui::size(to(band.width() as f32), to(band.height() as f32)),
            },
            corner_radii: Corners::all(px(0.0)),
            background: veil.into(),
            border_widths: Edges::all(px(0.0)),
            border_color: gpui::rgba(0x00000000).into(),
            border_style: gpui::BorderStyle::Solid,
        });
    }

    // The annotations.
    for mark in marks.iter().chain(preview.iter()) {
        paint_mark(window, mark, scale);
    }
    // The toolbar.
    paint_toolbar(window, toolbar, hover, scale);

    // The selection frame.
    if let Some(region) = region {
        if !region.is_empty() {
            // A black outline just outside the selection, then a white one on
            // the selection itself.
            draw_frame(window, region, gpui::rgba(0x000000ff).into(), scale, -1);
            draw_frame(window, region, gpui::rgba(0xffffffff).into(), scale, 0);

            if show_handles {
                for handle in [
                    Handle::TopLeft,
                    Handle::Top,
                    Handle::TopRight,
                    Handle::Right,
                    Handle::BottomRight,
                    Handle::Bottom,
                    Handle::BottomLeft,
                    Handle::Left,
                ] {
                    let (ax, ay) = match handle {
                        Handle::TopLeft => (region.left, region.top),
                        Handle::Top => ((region.left + region.right) / 2, region.top),
                        Handle::TopRight => (region.right, region.top),
                        Handle::Right => (region.right, (region.top + region.bottom) / 2),
                        Handle::BottomRight => (region.right, region.bottom),
                        Handle::Bottom => ((region.left + region.right) / 2, region.bottom),
                        Handle::BottomLeft => (region.left, region.bottom),
                        Handle::Left => (region.left, (region.top + region.bottom) / 2),
                    };
                    let half = match handle {
                        Handle::TopLeft
                        | Handle::TopRight
                        | Handle::BottomRight
                        | Handle::BottomLeft => CORNER_HALF,
                        _ => EDGE_HALF,
                    };

                    // A white square with a black border.
                    let square = CropRegion {
                        left: ax - half,
                        top: ay - half,
                        right: ax + half,
                        bottom: ay + half,
                    };
                    draw_frame(window, square, gpui::rgba(0x000000ff).into(), scale, 0);
                    window.paint_quad(gpui::PaintQuad {
                        bounds: Bounds {
                            origin: gpui::point(
                                to((square.left + 1) as f32),
                                to((square.top + 1) as f32),
                            ),
                            size: gpui::size(
                                to((square.width() - 2) as f32),
                                to((square.height() - 2) as f32),
                            ),
                        },
                        corner_radii: Corners::all(px(0.0)),
                        background: gpui::rgba(0xffffffff).into(),
                        border_widths: Edges::all(px(0.0)),
                        border_color: gpui::rgba(0x00000000).into(),
                        border_style: gpui::BorderStyle::Solid,
                    });
                }
            }
        }
    }


}

/// Draws a one-pixel outline just outside `region`.
///
/// `grow` shifts the outline outwards; `0` puts it on the region's edge.
fn draw_frame(window: &mut Window, region: CropRegion, color: gpui::Hsla, scale: f32, grow: i32) {
    let to = |device: f32| px(device / scale);

    let edges = [
        // top
        (
            region.left + grow,
            region.top + grow,
            region.right - grow,
            region.top + grow + 1,
        ),
        // bottom
        (
            region.left + grow,
            region.bottom + grow - 1,
            region.right - grow,
            region.bottom + grow,
        ),
        // left
        (
            region.left + grow,
            region.top + grow + 1,
            region.left + grow + 1,
            region.bottom - grow - 1,
        ),
        // right
        (
            region.right + grow - 1,
            region.top + grow + 1,
            region.right + grow,
            region.bottom - grow - 1,
        ),
    ];

    for (left, top, right, bottom) in edges {
        if right <= left || bottom <= top {
            continue;
        }
        window.paint_quad(gpui::PaintQuad {
            bounds: Bounds {
                origin: gpui::point(to(left as f32), to(top as f32)),
                size: gpui::size(to((right - left) as f32), to((bottom - top) as f32)),
            },
            corner_radii: Corners::all(px(0.0)),
            background: color.into(),
            border_widths: Edges::all(px(0.0)),
            border_color: gpui::rgba(0x00000000).into(),
            border_style: gpui::BorderStyle::Solid,
        });
    }
}

/// Paints one annotation.
fn paint_mark(window: &mut Window, mark: &Mark, scale: f32) {
    let color = colorref_to_rgba(mark.color);
    let (ax, ay) = mark.a;
    let (bx, by) = mark.b;
    let to = |value: f32| px(value / scale);

    match mark.kind {
        MarkKind::Rect => {
            let left = ax.min(bx);
            let top = ay.min(by);
            let right = ax.max(bx);
            let bottom = ay.max(by);
            window.paint_quad(gpui::PaintQuad {
                bounds: Bounds {
                    origin: gpui::point(to(left), to(top)),
                    size: gpui::size(to(right - left), to(bottom - top)),
                },
                corner_radii: Corners::all(px(0.0)),
                background: gpui::rgba(0x00000000).into(),
                border_widths: Edges::all(px(3.0 / scale)),
                border_color: color.into(),
                border_style: gpui::BorderStyle::Solid,
            });
        }
        MarkKind::Arrow => {
            let mut builder = gpui::PathBuilder::stroke(px(3.0 / scale));
            builder.move_to(gpui::point(to(ax), to(ay)));
            builder.line_to(gpui::point(to(bx), to(by)));

            let dx = bx - ax;
            let dy = by - ay;
            let len = (dx * dx + dy * dy).sqrt();
            if len > 3.0 {
                let (ux, uy) = (dx / len, dy / len);
                let head = 16.0f32.min(7.0f32.max(len * 0.30));
                for sign in [1.0f32, -1.0] {
                    let (rx, ry) = rotate(ux, uy, 0.45 * sign);
                    builder.move_to(gpui::point(to(bx), to(by)));
                    builder.line_to(gpui::point(to(bx - head * rx), to(by - head * ry)));
                }
            }

            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        }
    }
}

/// Paints the toolbar panel and its buttons.
fn paint_toolbar(
    window: &mut Window,
    toolbar: CropRegion,
    hover: Option<ToolButton>,
    scale: f32,
) {
    let to = |device: f32| px(device / scale);

    // The panel, with a one-pixel border.
    window.paint_quad(gpui::PaintQuad {
        bounds: Bounds {
            origin: gpui::point(to(toolbar.left as f32), to(toolbar.top as f32)),
            size: gpui::size(
                to(toolbar.width() as f32),
                to(toolbar.height() as f32),
            ),
        },
        corner_radii: Corners::all(px(0.0)),
        background: gpui::rgba(0x585860fe).into(),
        border_widths: Edges::all(px(0.0)),
        border_color: gpui::rgba(0x00000000).into(),
        border_style: gpui::BorderStyle::Solid,
    });
    window.paint_quad(gpui::PaintQuad {
        bounds: Bounds {
            origin: gpui::point(to((toolbar.left + 1) as f32), to((toolbar.top + 1) as f32)),
            size: gpui::size(
                to((toolbar.width() - 2) as f32),
                to((toolbar.height() - 2) as f32),
            ),
        },
        corner_radii: Corners::all(px(0.0)),
        background: gpui::rgba(0x26262afe).into(),
        border_widths: Edges::all(px(0.0)),
        border_color: gpui::rgba(0x00000000).into(),
        border_style: gpui::BorderStyle::Solid,
    });

    for (index, button) in BUTTONS.iter().enumerate() {
        let x = toolbar.left + TB_PAD + index as i32 * (BTN_SIZE + BTN_GAP);
        let y = toolbar.top + TB_PAD;
        let bounds = Bounds {
            origin: gpui::point(to(x as f32), to(y as f32)),
            size: gpui::size(to(BTN_SIZE as f32), to(BTN_SIZE as f32)),
        };

        if hover == Some(*button) {
            window.paint_quad(gpui::PaintQuad {
                bounds,
                corner_radii: Corners::all(px(0.0)),
                background: gpui::rgba(0x484852fe).into(),
                border_widths: Edges::all(px(0.0)),
                border_color: gpui::rgba(0x00000000).into(),
                border_style: gpui::BorderStyle::Solid,
            });
        }

        paint_button_icon(window, *button, bounds, scale);
    }
}

/// Paints the icon of a toolbar button.
fn paint_button_icon(
    window: &mut Window,
    button: ToolButton,
    bounds: Bounds<Pixels>,
    scale: f32,
) {
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y);
    let right = left + f32::from(bounds.size.width);
    let bottom = top + f32::from(bounds.size.height);
    let inset = 8.0 / scale;

    let color: gpui::Hsla = match button {
        ToolButton::Arrow => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Rect => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Undo | ToolButton::Redo => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Save => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Copy => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Float => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Cancel => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Color => gpui::rgba(0x00000000).into(),
    };

    match button {
        ToolButton::Color => {
            // The colour swatch.
            let swatch = Bounds {
                origin: gpui::point(px(left + inset), px(top + inset)),
                size: gpui::size(
                    px(f32::from(bounds.size.width) - inset * 2.0),
                    px(f32::from(bounds.size.height) - inset * 2.0),
                ),
            };
            window.paint_quad(gpui::PaintQuad {
                bounds: swatch,
                corner_radii: Corners::all(px(0.0)),
                background: gpui::rgba(0x00000000).into(),
                border_widths: Edges::all(px(1.0 / scale)),
                border_color: gpui::rgba(0x888890ff).into(),
                border_style: gpui::BorderStyle::Solid,
            });
        }
        ToolButton::Arrow => {
            let mut builder = gpui::PathBuilder::stroke(px(2.0 / scale));
            builder.move_to(gpui::point(px(left + inset), px(bottom - inset)));
            builder.line_to(gpui::point(px(right - inset), px(top + inset)));
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        }
        ToolButton::Rect => {
            let inner = Bounds {
                origin: gpui::point(px(left + inset), px(top + inset)),
                size: gpui::size(
                    px(f32::from(bounds.size.width) - inset * 2.0),
                    px(f32::from(bounds.size.height) - inset * 2.0),
                ),
            };
            window.paint_quad(gpui::PaintQuad {
                bounds: inner,
                corner_radii: Corners::all(px(0.0)),
                background: gpui::rgba(0x00000000).into(),
                border_widths: Edges::all(px(2.0 / scale)),
                border_color: color.into(),
                border_style: gpui::BorderStyle::Solid,
            });
        }
        ToolButton::Undo | ToolButton::Redo => {
            let undo = button == ToolButton::Undo;
            let cy = (top + bottom) / 2.0;
            let (xl, xr) = (left + 9.0 / scale, right - 9.0 / scale);
            let mut builder = gpui::PathBuilder::stroke(px(2.0 / scale));
            if undo {
                builder.move_to(gpui::point(px(xr), px(cy + 6.0 / scale)));
                builder.line_to(gpui::point(px(xr), px(cy)));
                builder.line_to(gpui::point(px(xl), px(cy)));
                builder.move_to(gpui::point(px(xl + 7.0 / scale), px(cy - 5.0 / scale)));
                builder.line_to(gpui::point(px(xl), px(cy)));
                builder.move_to(gpui::point(px(xl + 7.0 / scale), px(cy + 5.0 / scale)));
                builder.line_to(gpui::point(px(xl), px(cy)));
            } else {
                builder.move_to(gpui::point(px(xl), px(cy + 6.0 / scale)));
                builder.line_to(gpui::point(px(xl), px(cy)));
                builder.line_to(gpui::point(px(xr), px(cy)));
                builder.move_to(gpui::point(px(xr - 7.0 / scale), px(cy - 5.0 / scale)));
                builder.line_to(gpui::point(px(xr), px(cy)));
                builder.move_to(gpui::point(px(xr - 7.0 / scale), px(cy + 5.0 / scale)));
                builder.line_to(gpui::point(px(xr), px(cy)));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        }
        ToolButton::Save | ToolButton::Float => {
            let inner = Bounds {
                origin: gpui::point(px(left + 7.0 / scale), px(top + 7.0 / scale)),
                size: gpui::size(
                    px(f32::from(bounds.size.width) - 14.0 / scale),
                    px(f32::from(bounds.size.height) - 14.0 / scale),
                ),
            };
            window.paint_quad(gpui::PaintQuad {
                bounds: inner,
                corner_radii: Corners::all(px(0.0)),
                background: gpui::rgba(0x00000000).into(),
                border_widths: Edges::all(px(2.0 / scale)),
                border_color: color.into(),
                border_style: gpui::BorderStyle::Solid,
            });
        }
        ToolButton::Copy => {
            for (dx, dy) in [(7.0, 8.0), (13.0, 13.0)] {
                let inner = Bounds {
                    origin: gpui::point(px(left + dx / scale), px(top + dy / scale)),
                    size: gpui::size(
                        px(f32::from(bounds.size.width) - (dx + 7.0) / scale),
                        px(f32::from(bounds.size.height) - (dy + 7.0) / scale),
                    ),
                };
                window.paint_quad(gpui::PaintQuad {
                    bounds: inner,
                    corner_radii: Corners::all(px(0.0)),
                    background: gpui::rgba(0x00000000).into(),
                    border_widths: Edges::all(px(2.0 / scale)),
                    border_color: color.into(),
                    border_style: gpui::BorderStyle::Solid,
                });
            }
        }
        ToolButton::Cancel => {
            let mut builder = gpui::PathBuilder::stroke(px(2.0 / scale));
            builder.move_to(gpui::point(
                px(left + 9.0 / scale),
                px(top + 9.0 / scale),
            ));
            builder.line_to(gpui::point(
                px(right - 9.0 / scale),
                px(bottom - 9.0 / scale),
            ));
            builder.move_to(gpui::point(
                px(right - 9.0 / scale),
                px(top + 9.0 / scale),
            ));
            builder.line_to(gpui::point(
                px(left + 9.0 / scale),
                px(bottom - 9.0 / scale),
            ));
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        }
    }
}

/// Rotates a vector by `angle` radians (counter-clockwise).
fn rotate(vx: f32, vy: f32, angle: f32) -> (f32, f32) {
    let (s, c) = angle.sin_cos();
    (vx * c - vy * s, vx * s + vy * c)
}

/// Converts a Win32 `COLORREF` (0x00BBGGRR) to a GPUI colour.
fn colorref_to_rgba(colorref: u32) -> gpui::Rgba {
    let r = (colorref & 0xFF) as u32;
    let g = ((colorref >> 8) & 0xFF) as u32;
    let b = ((colorref >> 16) & 0xFF) as u32;
    gpui::rgba((r << 24) | (g << 16) | (b << 8) | 0xFF)
}
