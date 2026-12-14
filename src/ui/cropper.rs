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
use crate::pick::{element::ElementInfo, window::WindowInfo, PickResult, Picker};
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
use std::time::{Duration, Instant};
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

/// The anchor point of a handle, in capture-local device pixels.
fn handle_anchor(region: &CropRegion, handle: Handle) -> (i32, i32) {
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

/// The handle that is under the point, if there is one.
///
/// The corners are tested first, so that a narrow selection does not pick an
/// edge handle by mistake.
pub fn handle_at(region: Option<CropRegion>, point: (i32, i32)) -> Option<Handle> {
    let region = region?;

    for handle in [
        Handle::TopLeft,
        Handle::TopRight,
        Handle::BottomRight,
        Handle::BottomLeft,
    ] {
        let anchor = handle_anchor(&region, handle);
        if (point.0 - anchor.0).abs() <= HANDLE_HIT && (point.1 - anchor.1).abs() <= HANDLE_HIT {
            return Some(handle);
        }
    }
    for handle in [Handle::Top, Handle::Right, Handle::Bottom, Handle::Left] {
        let anchor = handle_anchor(&region, handle);
        if (point.0 - anchor.0).abs() <= HANDLE_HIT && (point.1 - anchor.1).abs() <= HANDLE_HIT {
            return Some(handle);
        }
    }
    None
}

/// The toolbar button that is under the point, if there is one.
pub fn button_at(toolbar: CropRegion, point: (i32, i32)) -> Option<ToolButton> {
    for (index, button) in BUTTONS.iter().enumerate() {
        let x = toolbar.left + TB_PAD + index as i32 * (BTN_SIZE + BTN_GAP);
        let y = toolbar.top + TB_PAD;
        let rect = CropRegion {
            left: x,
            top: y,
            right: x + BTN_SIZE,
            bottom: y + BTN_SIZE,
        };
        if rect.contains(point.0, point.1) {
            return Some(*button);
        }
    }
    None
}

/// Whether the two rectangles overlap.
fn intersects(a: CropRegion, b: CropRegion) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// The parts of the rectangle that are not covered by the hole.
pub fn subtract(rect: CropRegion, hole: CropRegion) -> Vec<CropRegion> {
    if !intersects(rect, hole) {
        return vec![rect];
    }

    let mut parts = Vec::new();

    // above the hole
    if hole.top > rect.top {
        parts.push(CropRegion {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: hole.top.min(rect.bottom),
        });
    }
    // below the hole
    if hole.bottom < rect.bottom {
        parts.push(CropRegion {
            left: rect.left,
            top: hole.bottom.max(rect.top),
            right: rect.right,
            bottom: rect.bottom,
        });
    }
    // left of the hole
    if hole.left > rect.left {
        parts.push(CropRegion {
            left: rect.left,
            top: hole.top.max(rect.top),
            right: hole.left.min(rect.right),
            bottom: hole.bottom.min(rect.bottom),
        });
    }
    // right of the hole
    if hole.right < rect.right {
        parts.push(CropRegion {
            left: hole.right.max(rect.left),
            top: hole.top.max(rect.top),
            right: rect.right,
            bottom: hole.bottom.min(rect.bottom),
        });
    }

    parts
}

/// Clamps the region into the bounds of the capture.
///
/// A selection may never leave the captured screen: a region outside of it
/// cannot be rendered, and the original app clamps it as well.
pub fn clamp_region(region: CropRegion, width: i32, height: i32) -> CropRegion {
    let mut clamped = region;
    clamped.left = clamped.left.clamp(0, width);
    clamped.right = clamped.right.clamp(0, width);
    clamped.top = clamped.top.clamp(0, height);
    clamped.bottom = clamped.bottom.clamp(0, height);
    if clamped.right < clamped.left {
        clamped.right = clamped.left;
    }
    if clamped.bottom < clamped.top {
        clamped.bottom = clamped.top;
    }
    clamped
}

/// Grows the region until it is at least [`MIN_CROP_SIZE`] wide and tall.
///
/// The region grows towards the inside of the capture, so that it stays where
/// the user dragged it.
pub fn enforce_min_size(region: CropRegion, width: i32, height: i32) -> CropRegion {
    let mut sized = region;
    if sized.right - sized.left < MIN_CROP_SIZE {
        let missing = MIN_CROP_SIZE - (sized.right - sized.left);
        if sized.right + missing <= width {
            sized.right += missing;
        } else {
            sized.left = (sized.right - MIN_CROP_SIZE).max(0);
        }
    }
    if sized.bottom - sized.top < MIN_CROP_SIZE {
        let missing = MIN_CROP_SIZE - (sized.bottom - sized.top);
        if sized.bottom + missing <= height {
            sized.bottom += missing;
        } else {
            sized.top = (sized.bottom - MIN_CROP_SIZE).max(0);
        }
    }
    sized
}

/// The region between two points, clamped into the capture.
pub fn region_from_drag(
    origin: (i32, i32),
    current: (i32, i32),
    width: i32,
    height: i32,
) -> CropRegion {
    let region = CropRegion {
        left: origin.0.min(current.0),
        top: origin.1.min(current.1),
        right: origin.0.max(current.0),
        bottom: origin.1.max(current.1),
    };
    clamp_region(region, width, height)
}

/// Moves the region by the given offset, without letting it leave the capture.
///
/// The region keeps its size: the movement stops at the edge of the capture.
pub fn move_region(start: CropRegion, delta: (i32, i32), width: i32, height: i32) -> CropRegion {
    let dx = delta.0.clamp(-start.left, width - start.right);
    let dy = delta.1.clamp(-start.top, height - start.bottom);
    CropRegion {
        left: start.left + dx,
        top: start.top + dy,
        right: start.right + dx,
        bottom: start.bottom + dy,
    }
}

/// Resizes the region by dragging `handle` to `current`.
///
/// The result is clamped into the capture and is never smaller than
/// [`MIN_CROP_SIZE`].
pub fn resize_region(
    start: CropRegion,
    handle: Handle,
    current: (i32, i32),
    width: i32,
    height: i32,
) -> CropRegion {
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
    let clamped = clamp_region(region, width, height);
    enforce_min_size(clamped, width, height)
}

/// The candidate positions of the toolbar, in the order they are tried.
///
/// Before a selection is made, the toolbar sits in the corner of the screen.
pub fn toolbar_candidates(
    region: Option<CropRegion>,
    width: i32,
    height: i32,
    toolbar_width: i32,
    toolbar_height: i32,
) -> Vec<CropRegion> {
    let Some(region) = region else {
        return vec![CropRegion {
            left: width - 16 - toolbar_width,
            top: height - 16 - toolbar_height,
            right: width - 16,
            bottom: height - 16,
        }];
    };

    vec![
        // right below the selection
        CropRegion {
            left: region.right + TB_GAP,
            top: region.bottom + TB_GAP,
            right: region.right + TB_GAP + toolbar_width,
            bottom: region.bottom + TB_GAP + toolbar_height,
        },
        // below the selection, aligned with its right edge
        CropRegion {
            left: region.right - toolbar_width,
            top: region.bottom + TB_GAP,
            right: region.right,
            bottom: region.bottom + TB_GAP + toolbar_height,
        },
        // right of the selection, aligned with its bottom edge
        CropRegion {
            left: region.right + TB_GAP,
            top: region.bottom - toolbar_height,
            right: region.right + TB_GAP + toolbar_width,
            bottom: region.bottom,
        },
    ]
}

/// The place the toolbar goes.
///
/// The first candidate that lies completely inside the capture wins; when none
/// of them fits, the toolbar ends up in the corner of the screen.
pub fn pick_toolbar_rect(
    region: Option<CropRegion>,
    width: i32,
    height: i32,
    toolbar_width: i32,
    toolbar_height: i32,
) -> CropRegion {
    for candidate in toolbar_candidates(region, width, height, toolbar_width, toolbar_height) {
        if candidate.left >= 0
            && candidate.top >= 0
            && candidate.right <= width
            && candidate.bottom <= height
        {
            return candidate;
        }
    }

    let x = (width - toolbar_width).max(0);
    let y = (height - toolbar_height).max(0);
    CropRegion {
        left: x,
        top: y,
        right: x + toolbar_width,
        bottom: y + toolbar_height,
    }
}

/// The place the size bubble goes.
///
/// The bubble follows the selection, but it must never cover the toolbar, so
/// a candidate that would overlap it is skipped.
pub fn pick_bubble_rect(
    region: CropRegion,
    bubble_width: i32,
    bubble_height: i32,
    toolbar: CropRegion,
    width: i32,
    height: i32,
) -> CropRegion {
    let candidates = [
        // below the selection, aligned with its right edge
        CropRegion {
            left: region.right - bubble_width,
            top: region.bottom + BUBBLE_GAP,
            right: region.right,
            bottom: region.bottom + BUBBLE_GAP + bubble_height,
        },
        // above the selection, aligned with its right edge
        CropRegion {
            left: region.right - bubble_width,
            top: region.top - BUBBLE_GAP - bubble_height,
            right: region.right,
            bottom: region.top - BUBBLE_GAP,
        },
        // inside the selection, at its top-left corner
        CropRegion {
            left: region.left,
            top: region.top,
            right: region.left + bubble_width,
            bottom: region.top + bubble_height,
        },
    ];

    for candidate in candidates {
        if candidate.left < 0
            || candidate.top < 0
            || candidate.right > width
            || candidate.bottom > height
        {
            continue;
        }
        if intersects(candidate, toolbar) {
            continue;
        }
        return candidate;
    }

    // Nothing fits: the bubble goes into the corner of the selection.
    candidates[2]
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

impl ToolButton {
    /// The name of the button, shown as a tooltip.
    fn label(&self) -> &'static str {
        match self {
            ToolButton::Color => "标注颜色",
            ToolButton::Arrow => "箭头标注",
            ToolButton::Rect => "矩形标注",
            ToolButton::Undo => "撤销",
            ToolButton::Redo => "重做",
            ToolButton::Save => "保存",
            ToolButton::Copy => "复制到剪贴板",
            ToolButton::Float => "悬浮",
            ToolButton::Cancel => "取消",
        }
    }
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
pub const TB_GAP: i32 = 10;

/// The radius within which a resize handle is picked up, in device pixels.
const HANDLE_HIT: i32 = 7;
/// Half the side length of a corner handle, in device pixels.
const CORNER_HALF: i32 = 5;
/// Half the side length of an edge handle, in device pixels.
const EDGE_HALF: i32 = 4;

/// The smallest size a selection may have, in device pixels.
pub const MIN_CROP_SIZE: i32 = 4;
/// The distance between the selection and the size bubble, in device pixels.
const BUBBLE_GAP: i32 = 6;
/// The font size of the size bubble, in logical pixels.
const BUBBLE_FONT: f32 = 13.0;
/// The height of the size bubble, in logical pixels.
const BUBBLE_HEIGHT: f32 = 24.0;
/// The estimated width of one character of the size bubble, in logical pixels.
const BUBBLE_CHAR_WIDTH: f32 = 8.0;
/// The horizontal padding of the size bubble, in logical pixels.
const BUBBLE_PADDING: f32 = 16.0;
/// How long a temporary hint stays visible, in milliseconds.
const HINT_TIMEOUT_MS: u64 = 3_000;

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
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// The selection at that moment.
    pub region: Option<CropRegion>,
    /// The annotations at that moment.
    pub marks: Vec<Mark>,
}

/// The undo history of the cropper.
///
/// The history is a list of snapshots with a cursor. The selection and the
/// annotations live on the same timeline, so that one `Ctrl+Z` walks through
/// both of them.
#[derive(Clone, Debug)]
pub struct History {
    states: Vec<Snapshot>,
    index: usize,
}

impl History {
    /// A history that holds the empty state.
    pub fn new() -> Self {
        Self {
            states: vec![Snapshot {
                region: None,
                marks: Vec::new(),
            }],
            index: 0,
        }
    }

    /// Pushes the state, unless it is the one that is current already.
    ///
    /// A step that does not change anything is not a step: a click without a
    /// drag would otherwise fill the history with states that undo to
    /// themselves.
    pub fn push(&mut self, snapshot: Snapshot) {
        if self.states.get(self.index) == Some(&snapshot) {
            return;
        }
        self.states.truncate(self.index + 1);
        self.states.push(snapshot);
        self.index = self.states.len() - 1;
    }

    /// Whether there is a step to undo.
    pub fn can_undo(&self) -> bool {
        self.index > 0
    }

    /// Whether there is a step to redo.
    pub fn can_redo(&self) -> bool {
        self.index + 1 < self.states.len()
    }

    /// The state that is one step back.
    pub fn undo(&mut self) -> Option<&Snapshot> {
        if !self.can_undo() {
            return None;
        }
        self.index -= 1;
        self.states.get(self.index)
    }

    /// The state that is one step forward.
    pub fn redo(&mut self) -> Option<&Snapshot> {
        if !self.can_redo() {
            return None;
        }
        self.index += 1;
        self.states.get(self.index)
    }

    /// The state that is current.
    pub fn current(&self) -> &Snapshot {
        &self.states[self.index]
    }
}

/// What the picker found under the mouse.
#[derive(Clone, Debug)]
pub(crate) struct Suggestion {
    /// The window under the mouse, when there is one.
    ///
    /// There is no window under the mouse when the mouse is over the desktop
    /// or over the task bar: they are never a suggestion.
    pub(crate) window: Option<WindowInfo>,
    /// The element under the mouse, when there is one.
    pub(crate) element: Option<ElementInfo>,
    /// The point the window was looked for.
    pub(crate) point: (i32, i32),
}

impl Suggestion {
    /// The rectangle that is offered: the element when there is one, the
    /// window otherwise.
    fn target(&self) -> Option<RECT> {
        match (&self.element, &self.window) {
            (Some(element), _) => Some(element.rect),
            (None, Some(window)) => Some(window.rect),
            (None, None) => None,
        }
    }

    /// The text of the bubble that describes the suggestion.
    fn label(&self) -> String {
        match &self.element {
            Some(element) => {
                // The content area of an ordinary application has no name of
                // its own: the title of the window is the better name.
                let name = if !element.name.is_empty() {
                    element.name.as_str()
                } else {
                    match &self.window {
                        Some(window) if !window.title.is_empty() => window.title.as_str(),
                        _ => "未命名",
                    }
                };
                format!("元素：{}（{}）　·　单击选用", name, element.kind)
            }
            None => match &self.window {
                Some(window) => {
                    if window.title.is_empty() {
                        "窗口：未命名窗口　·　单击选用".to_string()
                    } else {
                        format!("窗口：{}　·　单击选用", window.title)
                    }
                }
                None => String::new(),
            },
        }
    }
}

/// Whether a new window result makes the element that is shown obsolete.
///
/// The rules are the ones of the original app:
///
/// ① the window appeared, disappeared or is another one: the element
///    belongs to the window that was there before, so it is dropped;
/// ② the mouse moved, but is still **inside** the element: the element is
///    still the one under the mouse, so it is kept. This is what keeps the
///    box from flickering between the element and the window that is around
///    it;
/// ③ the mouse moved out of the element: it is dropped.
pub(crate) fn window_result_invalidates_element(
    current: &Suggestion,
    next: &Suggestion,
) -> bool {
    // ① The window appeared or disappeared.
    if current.window.is_some() != next.window.is_some() {
        return true;
    }
    // ① Another window is under the mouse.
    if let (Some(current_window), Some(next_window)) = (&current.window, &next.window) {
        if current_window.hwnd != next_window.hwnd {
            return true;
        }
    }
    if current.point != next.point {
        // ② The mouse is still on the element.
        if let Some(element) = &current.element {
            if crate::pick::window::contains(element.rect, next.point) {
                return false;
            }
        }
        // ③ The mouse has left the element.
        return true;
    }
    false
}

/// Whether an element result may be shown.
///
/// The recognition is asynchronous: the element was found for a point, and
/// the mouse may have moved on since then. The element is also only good for
/// the window that is under the mouse now: it was found in the window that
/// was there when the question was asked.
///
/// `cursor` is the point the mouse is at now.
pub(crate) fn merge_element(
    current: &mut Suggestion,
    element: ElementInfo,
    point: (i32, i32),
    cursor: (i32, i32),
) -> bool {
    // The mouse has moved on: the element is out of date.
    if point != cursor {
        return false;
    }
    // The element has to belong to the window that is under the mouse.
    match &current.window {
        Some(window) if window.hwnd == element.hwnd => {
            current.element = Some(element);
            true
        }
        _ => {
            current.element = None;
            false
        }
    }
}

/// The rectangle that a click on the suggestion adopts.
///
/// The element wins over the window: it is the more specific one. The click
/// has to be inside the target, otherwise the mouse has moved away from the
/// suggestion and the click belongs to the desktop.
pub(crate) fn resolve_target(suggestion: &Suggestion, click: (i32, i32)) -> Option<RECT> {
    if let Some(element) = &suggestion.element {
        if crate::pick::window::contains(element.rect, click) {
            return Some(element.rect);
        }
    }
    let window = suggestion.window.as_ref()?;
    if crate::pick::window::contains(window.rect, click) {
        return Some(window.rect);
    }
    None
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
    history: History,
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
    /// A temporary hint that replaces the default one for a few seconds.
    hint: Option<(String, Instant)>,
    /// The window that was in front before the cropper opened.
    ///
    /// The cropper takes the focus, and the user gets it back when the
    /// cropper closes.
    previous_foreground: Option<isize>,
    /// The background picker, which recognises the window and the element
    /// under the mouse.
    picker: Option<Picker>,
    /// What is under the mouse right now.
    suggestion: Option<Suggestion>,
    /// The suggestion that was under the mouse when the mouse was pressed.
    ///
    /// The click adopts it, a drag is a manual selection.
    pending_adopt: Option<Suggestion>,
    /// The point the last pick was requested for.
    last_pick_point: Option<(i32, i32)>,
    /// The point the mouse is at, in screen pixels.
    ///
    /// It is kept even while the recognition is paused, so that the
    /// recognition can start again at the place the mouse is at when the
    /// selection is cancelled.
    cursor_point: Option<(i32, i32)>,
}

/// The handle of the cropper window, so that it can be closed from another
/// thread.
static CROP_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Closes the cropper window.
///
/// The self test uses this to close the example after a while.
pub fn close_window() {
    let hwnd = CROP_WINDOW.load(std::sync::atomic::Ordering::SeqCst);
    if hwnd == 0 {
        return;
    }
    // SAFETY: the handle comes from the window that owns it.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            Some(windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void)),
            windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        );
    }
}

/// Opens the cropper over the given capture.
///
/// `covers_everything` tells whether the capture holds the whole virtual
/// screen; if it does not, the cropper says so, because the other monitors
/// have a different scale factor.
pub fn open(
    cx: &mut App,
    capture: CapturedScreen,
    process_name: String,
    covers_everything: bool,
) {
    open_inner(cx, capture, process_name, covers_everything, None)
}

/// Opens the cropper with an example selection, for the eye.
///
/// The self test uses this to show what the cropper looks like.
pub fn open_example(cx: &mut App, capture: CapturedScreen, process_name: String) {
    open_inner(cx, capture, process_name, true, Some(example()))
}

/// An example selection with two annotations.
fn example() -> (CropRegion, Vec<Mark>) {
    let region = CropRegion {
        left: 200,
        top: 150,
        right: 700,
        bottom: 500,
    };
    let marks = vec![
        Mark {
            kind: MarkKind::Arrow,
            a: (250.0, 200.0),
            b: (450.0, 320.0),
            color: 0x0000_00FF,
        },
        Mark {
            kind: MarkKind::Rect,
            a: (500.0, 200.0),
            b: (650.0, 300.0),
            color: 0x0000_00FF,
        },
    ];
    (region, marks)
}

/// Opens the cropper, with an optional example selection.
fn open_inner(
    cx: &mut App,
    capture: CapturedScreen,
    process_name: String,
    covers_everything: bool,
    example: Option<(CropRegion, Vec<Mark>)>,
) {
    let settings = Settings::load();
    let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::from_elem(
        image::Frame::new(to_gpu_image(&capture.image)),
        1,
    )));


    let mut cropper = Cropper {
        capture: Arc::new(capture),
        process_name,
        settings,
        texture,
        region: None,
        marks: Vec::new(),
        preview: None,
        // The history starts with the empty state, so that the very first
        // step can be undone as well.
        history: History::new(),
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
        hint: None,
        previous_foreground: crate::win::process::foreground_window(),
        picker: Some(Picker::start()),
        suggestion: None,
        pending_adopt: None,
        last_pick_point: None,
        cursor_point: None,
    };

    if !covers_everything {
        cropper.set_hint("显示器缩放比例不同，区域截图只覆盖主显示器所在的区域。");
    }

    if let Some((region, marks)) = example {
        cropper.region = Some(region);
        cropper.marks = marks;
        cropper.push_history();
    }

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

            // The results of the recognition arrive on a background thread.
            // The task hands them over to the cropper and asks for a redraw:
            // the element is found a good deal later than the window, and
            // without the redraw the box would only show up when the mouse
            // happens to move again.
            let results = cropper
                .picker
                .as_mut()
                .and_then(|picker| picker.take_results());

            cx.new(|cx| {
                if let Some(results) = results {
                    cx.spawn(async move |weak, cx: &mut gpui::AsyncApp| {
                        while let Ok(result) = results.recv().await {
                            cx.update(|app| {
                                weak.update(app, |cropper: &mut Cropper, cx| {
                                    cropper.apply_result(result);
                                    cx.notify();
                                })
                                .ok();
                            });
                        }
                    })
                    .detach();
                }
                cropper
            })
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
        self.history.push(Snapshot {
            region: self.region,
            marks: self.marks.clone(),
        });
    }

    fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Steps one step back in the history.
    fn undo(&mut self) {
        let had_selection = self.region.is_some();
        if let Some(snapshot) = self.history.undo() {
            self.region = snapshot.region;
            self.marks = snapshot.marks.clone();
            self.after_selection_changed(had_selection);
        }
    }

    /// Steps one step forward in the history.
    fn redo(&mut self) {
        let had_selection = self.region.is_some();
        if let Some(snapshot) = self.history.redo() {
            self.region = snapshot.region;
            self.marks = snapshot.marks.clone();
            self.after_selection_changed(had_selection);
        }
    }

    /// Reacts to a change of the selection.
    ///
    /// The recognition is paused while there is a selection. When the
    /// selection appears or disappears, the recognition starts again at the
    /// place the mouse is at.
    fn after_selection_changed(&mut self, had_selection: bool) {
        if had_selection == self.region.is_some() {
            return;
        }
        self.resume_recognition();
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



    /// Finds the handle under the given device-pixel point.
    fn hit_handle(&self, point: (i32, i32)) -> Option<Handle> {
        if self.tool != Tool::Select {
            return None;
        }
        handle_at(self.region, point)
    }

    /// The panel rectangle of the toolbar, in capture-local device pixels.
    fn toolbar_rect(&self) -> CropRegion {
        let (width, height) = self.capture_size();
        let tb_width =
            TB_PAD * 2 + BUTTONS.len() as i32 * BTN_SIZE + (BUTTONS.len() as i32 - 1) * BTN_GAP;
        let tb_height = TB_PAD * 2 + BTN_SIZE;

        pick_toolbar_rect(self.region, width, height, tb_width, tb_height)
    }

    /// The index of the button the mouse hovers over.
    fn hovered_button_index(&self) -> Option<usize> {
        let hover = self.hover?;
        BUTTONS.iter().position(|button| *button == hover)
    }

    /// The rectangle of the tooltip, in capture-local device pixels.
    ///
    /// The tooltip sits above the toolbar, centred on the button.
    fn tooltip_rect(&self) -> Option<CropRegion> {
        let index = self.hovered_button_index()?;
        let button = self.button_rect(index);
        let toolbar = self.toolbar_rect();

        let text = self.hover?.label();
        let characters = text.chars().count() as f32;
        let width = ((characters * BUBBLE_CHAR_WIDTH + BUBBLE_PADDING) as i32).max(48);
        let height = BUBBLE_HEIGHT as i32;

        let center = (button.left + button.right) / 2;
        let left = (center - width / 2).clamp(0, self.capture_size().0 - width);
        let top = (toolbar.top - height - 4).max(0);

        Some(CropRegion {
            left,
            top,
            right: left + width,
            bottom: top + height,
        })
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
        button_at(self.toolbar_rect(), point)
    }

    /// Renders the selection with the annotations on top.
    fn render_selection(&self) -> Result<BgraImage> {
        let region = self.effective_region();
        crate::pipeline::render_region(&self.capture, region.to_rect(), &self.marks)
    }

    /// The selection in screen coordinates, for the save effects.
    fn selection_screen_rect(&self) -> RECT {
        let region = self.effective_region();
        RECT {
            left: self.capture.origin_x + region.left,
            top: self.capture.origin_y + region.top,
            right: self.capture.origin_x + region.right,
            bottom: self.capture.origin_y + region.bottom,
        }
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

        let screen_rect = self.selection_screen_rect();

        match publish_image(&image, &self.process_name, &self.settings, screen_rect) {
            Ok(path) => eprintln!("[snapall] saved {}", path.display()),
            Err(error) => eprintln!("[snapall] the screenshot could not be saved: {error}"),
        }

        self.close(window);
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
        } else {
            // The copy does not write a file, so there is no shutter sound;
            // the balloon tells the user that the clipboard has the picture.
            crate::win::agent::notify("已复制到剪贴板");

            // The original app shows the thumbnail as well, so that the user
            // sees what was copied.
            if let Err(error) =
                crate::win::effects::show_save_thumbnail(&image, self.selection_screen_rect())
            {
                eprintln!("[snapall] warning: the thumbnail could not be shown: {error}");
            }
        }

        self.close(window);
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
        self.close(window);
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

        // A click on the suggestion adopts it; the snapshot is taken now,
        // because the recognition may change while the mouse is down.
        let screen = self.screen_point(point);
        if let Some(suggestion) = self.suggestion.clone() {
            if resolve_target(&suggestion, screen).is_some() {
                self.pending_adopt = Some(suggestion);
            }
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
                // A press inside the selection moves it.
                let inside = self.region.is_some_and(|r| r.contains(point.0, point.1));
                if inside {
                    self.drag = DragState {
                        mode: DragMode::MoveSelection,
                        origin: point,
                        start_rect: self.region.unwrap(),
                    };
                } else if self.region.is_some() {
                    // Outside of an existing selection the drag is ignored: the
                    // selection may only be resized and moved, a stray click
                    // must not throw away the framing. `Esc` cancels it.
                    self.set_hint("裁剪框只能调整大小和位置；按 Esc 取消选区");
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

        // The recognition asks what is under the mouse.
        self.request_pick(point);

        match self.drag.mode {
            DragMode::None => {}
            DragMode::NewSelection => {
                let origin = self.drag.origin;
                let (width, height) = self.capture_size();
                self.region = Some(region_from_drag(origin, point, width, height));
            }
            DragMode::MoveSelection => {
                let dx = point.0 - self.drag.origin.0;
                let dy = point.1 - self.drag.origin.1;
                let start = self.drag.start_rect;
                let (width, height) = self.capture_size();
                self.region = Some(move_region(start, (dx, dy), width, height));
            }
            DragMode::Resize(handle) => {
                let start = self.drag.start_rect;
                let (width, height) = self.capture_size();
                self.region = Some(resize_region(start, handle, point, width, height));
            }
            DragMode::Annotate => {
                if let Some(preview) = self.preview.as_mut() {
                    preview.b = (point.0 as f32, point.1 as f32);
                }
            }
        }
    }

    /// Handles the mouse being released.
    fn on_mouse_up(&mut self, position: Point<Pixels>, window: &mut Window, click_count: usize) {
        match self.drag.mode {
            DragMode::Annotate => {
                if let Some(preview) = self.preview.take() {
                    // A click without a drag does not create a mark.
                    if (preview.a.0 - preview.b.0).abs() >= 1.0
                        || (preview.a.1 - preview.b.1).abs() >= 1.0
                    {
                        self.marks.push(preview);
                        self.push_history();
                        // The annotation tools are one-shot tools: the tool
                        // returns to the selection mode, so that the next drag
                        // moves the selection instead of drawing another mark.
                        self.tool = Tool::Select;
                    }
                }
            }
            DragMode::NewSelection | DragMode::MoveSelection | DragMode::Resize(_) => {
                if let Some(region) = self.region {
                    if region.is_empty() {
                        self.region = None;
                        // The click did not create a selection: the
                        // recognition, which was paused while the mouse was
                        // down, starts again.
                        self.after_selection_changed(true);
                    } else {
                        self.push_history();
                    }
                }
            }
            DragMode::None => {}
        }

        self.drag.mode = DragMode::None;

        // A click on the suggestion adopts it; a drag is a manual selection
        // and wins over the suggestion.
        if let Some(suggestion) = self.pending_adopt.take() {
            let screen = self.screen_point(self.device_point(window, position));
            // The element wins over the window, and the click has to be
            // inside the target.
            if let Some(target) = resolve_target(&suggestion, screen) {
                if self.region.is_none() {
                    // The window may reach over the edge of the capture: the
                    // adopted region is clamped into it.
                    let (width, height) = self.capture_size();
                    let region = clamp_region(self.to_capture_rect(target), width, height);
                    if !region.is_empty() {
                        self.region = Some(region);
                        self.push_history();
                        self.set_hint("已采纳识别到的区域。");
                        return;
                    }
                }
            }
        }

        // A double click inside the selection saves it, like the original app.
        if click_count >= 2 {
            let point = self.device_point(window, position);
            if self.hit_button(point).is_some() {
                // Double clicks on the toolbar are ignored.
                return;
            }
            match self.region {
                Some(region) if region.contains(point.0, point.1) => self.save(window),
                _ => self.set_hint("请在裁剪框内双击以保存"),
            }
        }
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
            ToolButton::Undo => {
                if self.can_undo() {
                    self.undo();
                } else {
                    self.set_hint("没有可撤销的操作");
                }
            }
            ToolButton::Redo => {
                if self.can_redo() {
                    self.redo();
                } else {
                    self.set_hint("没有可重做的操作");
                }
            }
            ToolButton::Save => self.save(window),
            ToolButton::Copy => self.copy(window),
            ToolButton::Float => self.float(window),
            ToolButton::Cancel => self.close(window),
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
                if !self.cancel_selection() {
                    self.close(window);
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

    /// Closes the cropper and gives the focus back to the window that had it.
    fn close(&mut self, window: &mut Window) {
        if let Some(previous) = self.previous_foreground.take() {
            // SAFETY: the handle comes from the window manager.
            let previous = windows::Win32::Foundation::HWND(previous as *mut core::ffi::c_void);
            if !previous.is_invalid() {
                // SAFETY: the window is still alive.
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(previous);
                }
            }
        }
        window.remove_window();
    }

    /// Whether the recognition may run.
    ///
    /// As soon as there is a selection, the recognition pauses: it does not
    /// ask, it does not accept results and it draws nothing.
    fn recognition_enabled(&self) -> bool {
        self.region.is_none()
    }

    /// The point in screen coordinates.
    fn screen_point(&self, point: (i32, i32)) -> (i32, i32) {
        (
            point.0 + self.capture.origin_x,
            point.1 + self.capture.origin_y,
        )
    }

    /// The rectangle in capture-local coordinates.
    fn to_capture_rect(&self, rect: RECT) -> CropRegion {
        CropRegion {
            left: rect.left - self.capture.origin_x,
            top: rect.top - self.capture.origin_y,
            right: rect.right - self.capture.origin_x,
            bottom: rect.bottom - self.capture.origin_y,
        }
    }

    /// Asks the picker what is under the mouse.
    fn request_pick(&mut self, point: (i32, i32)) {
        let screen = self.screen_point(point);
        // The place of the mouse is kept even while the recognition is
        // paused: when the selection is cancelled, the recognition starts
        // again where the mouse is.
        self.cursor_point = Some(screen);
        self.ask_picker(screen);
    }

    /// Asks the picker about a point.
    fn ask_picker(&mut self, screen: (i32, i32)) {
        // The first line of defence: while there is a selection, nothing is
        // asked at all.
        if !self.recognition_enabled() {
            return;
        }
        if self.last_pick_point == Some(screen) {
            return;
        }
        self.last_pick_point = Some(screen);

        if let Some(picker) = &self.picker {
            picker.request(screen);
        }
    }

    /// Starts the recognition again at the place the mouse is at.
    ///
    /// The suggestion that is on the screen belongs to the selection that was
    /// just cancelled, so it is dropped.
    fn resume_recognition(&mut self) {
        self.suggestion = None;
        self.last_pick_point = None;
        if let Some(point) = self.cursor_point {
            self.ask_picker(point);
        }
    }

    /// Takes a result of the picker and puts it on the screen.
    fn apply_result(&mut self, result: PickResult) {
        // The second line of defence: a result that arrives while there is a
        // selection is dropped.
        if !self.recognition_enabled() {
            return;
        }

        match result {
            PickResult::Window { info, point } => {
                let next = Suggestion {
                    window: info,
                    element: None,
                    point,
                };
                // The element that is on the screen survives when the mouse
                // only moved inside it.
                let element = match &self.suggestion {
                    Some(current) if !window_result_invalidates_element(current, &next) => {
                        current.element.clone()
                    }
                    _ => None,
                };
                self.suggestion = Some(Suggestion {
                    element,
                    ..next
                });
            }
            PickResult::Element { info, point } => {
                let Some(current) = &mut self.suggestion else {
                    return;
                };
                let cursor = self.cursor_point.unwrap_or(point);
                merge_element(current, info, point, cursor);
            }
        }
    }

    /// The rectangle of the bubble that describes the suggestion.
    ///
    /// The bubble sits above the target, at its left edge; when there is no
    /// room above, it goes below the target. That is where the original app
    /// puts it.
    fn suggestion_bubble_rect(&self, target: CropRegion, text: &str) -> CropRegion {
        let characters = text.chars().count() as f32;
        let width = (characters * BUBBLE_CHAR_WIDTH + BUBBLE_PADDING) as i32;
        let height = BUBBLE_HEIGHT as i32;
        let (screen_width, screen_height) = self.capture_size();

        let mut top = target.top - height - 12;
        if top < 0 {
            top = target.bottom + 6;
        }
        let left = target.left.clamp(0, (screen_width - width).max(0));
        let top = top.clamp(0, (screen_height - height).max(0));

        CropRegion {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    /// The suggestion that is drawn, if there is one.
    ///
    /// The third line of defence: while there is a selection, nothing is
    /// drawn.
    fn drawn_suggestion(&self) -> Option<&Suggestion> {
        if !self.recognition_enabled() {
            return None;
        }
        let suggestion = self.suggestion.as_ref()?;
        if suggestion.window.is_none() && suggestion.element.is_none() {
            return None;
        }
        Some(suggestion)
    }

    /// Shows a temporary hint at the bottom of the screen.
    ///
    /// The hint replaces the default one, so that the user sees why an action
    /// did nothing. It is shown for at least [`HINT_TIMEOUT_MS`]; afterwards it
    /// goes back to the default one at the next redraw (the cropper redraws
    /// whenever the mouse moves).
    fn set_hint(&mut self, text: impl Into<String>) {
        self.hint = Some((
            text.into(),
            Instant::now() + Duration::from_millis(HINT_TIMEOUT_MS),
        ));
    }

    /// The hint that is shown at the bottom of the screen.
    fn hint_text(&self) -> String {
        if let Some((text, deadline)) = &self.hint {
            if Instant::now() < *deadline {
                return text.clone();
            }
        }

        if self.region.is_some() {
            "拖动裁剪框四角改大小 · 拖动框内移动 · 工具栏跟着框走 · Ctrl+Z 撤销 · 双击裁剪框保存"
                .to_string()
        } else {
            "拖动鼠标框选区域 · 双击裁剪框保存 · 工具栏可标注 · Ctrl+Z 撤销".to_string()
        }
    }

    /// Cancels the selection and returns to the selection mode.
    ///
    /// The original app uses this for the right mouse button *and* for the
    /// escape key, so that both entrances behave exactly the same. It reports
    /// whether there was a selection to cancel.
    fn cancel_selection(&mut self) -> bool {
        if self.region.is_none() {
            return false;
        }

        self.region = None;
        self.tool = Tool::Select;
        self.push_history();
        // The recognition was paused by the selection; it starts again at the
        // place the mouse is at.
        self.resume_recognition();
        self.set_hint("已取消选区，识别恢复（Esc 再按一次退出截图）");
        true
    }

    /// Handles a press of the right mouse button: it cancels the selection.
    fn on_right_mouse_down(&mut self) {
        if !self.ready {
            return;
        }
        self.cancel_selection();
    }

    /// The text of the size bubble, for example "1920 × 1080".
    fn bubble_text(&self) -> Option<String> {
        let region = self.region?;
        if region.is_empty() {
            return None;
        }
        Some(format!("{} × {}", region.width(), region.height()))
    }

    /// The rectangle of the size bubble, in capture-local device pixels.
    fn bubble_rect(&self, scale: f32) -> Option<CropRegion> {
        let region = self.region?;
        if region.is_empty() {
            return None;
        }
        let text = self.bubble_text()?;
        let characters = text.chars().count() as f32;
        let bubble_width =
            ((characters * BUBBLE_CHAR_WIDTH + BUBBLE_PADDING) * scale).round() as i32;
        let bubble_height = (BUBBLE_HEIGHT * scale).round() as i32;
        let (width, height) = self.capture_size();

        Some(pick_bubble_rect(
            region,
            bubble_width,
            bubble_height,
            self.toolbar_rect(),
            width,
            height,
        ))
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
        let hint = self.hint_text();
        let can_undo = self.can_undo();
        let can_redo = self.can_redo();
        let bubble = self.bubble_rect(scale);
        let bubble_text = self.bubble_text();
        let tooltip = self.tooltip_rect();
        let tooltip_text = self.hover.map(|button| button.label());

        // The suggestion of the recognition: the element if there is one, the
        // window otherwise.
        let suggestion = self.drawn_suggestion().cloned();
        let suggestion_target = suggestion
            .as_ref()
            .and_then(|suggestion| suggestion.target())
            .map(|target| self.to_capture_rect(target));
        // The window is only drawn as a dashed frame when there is an
        // element: the dashed frame shows the window the element belongs to.
        let suggestion_window = match &suggestion {
            Some(suggestion) if suggestion.element.is_some() => suggestion
                .window
                .as_ref()
                .map(|window| self.to_capture_rect(window.rect)),
            _ => None,
        };
        let suggestion_label = suggestion.as_ref().map(|suggestion| suggestion.label());
        let suggestion_bubble = match (suggestion_target, suggestion_label.as_deref()) {
            (Some(target), Some(label)) => Some(self.suggestion_bubble_rect(target, label)),
            _ => None,
        };
        // The element that was recognised is not dimmed, like the selection.
        let bright = suggestion.as_ref().and_then(|suggestion| {
            suggestion
                .element
                .as_ref()
                .map(|element| self.to_capture_rect(element.rect))
        });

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
                move |event, window, cx| {
                    entity.update(cx, |this, cx| {
                        this.on_mouse_up(event.position, window, event.click_count);
                        cx.notify();
                    });
                }
            })
            .on_mouse_down(MouseButton::Right, {
                let entity = entity.clone();
                move |_event, _window, cx| {
                    entity.update(cx, |this, cx| {
                        this.on_right_mouse_down();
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
                            bubble,
                            can_undo,
                            can_redo,
                            suggestion_target,
                            suggestion_window,
                            bright,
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
                    .child(gpui::SharedString::from(hint)),
            )
            // The size bubble: the size of the selection in pixels.
            .child(
                div()
                    .absolute()
                    .left(px(bubble.map(|b| b.left as f32).unwrap_or(0.0) / scale))
                    .top(px(bubble.map(|b| b.top as f32).unwrap_or(0.0) / scale))
                    .w(px(bubble.map(|b| b.width() as f32).unwrap_or(0.0) / scale))
                    .h(px(bubble.map(|b| b.height() as f32).unwrap_or(0.0) / scale))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(gpui::rgba(0xe1e1e8ff))
                    .text_size(px(BUBBLE_FONT))
                    .child(gpui::SharedString::from(bubble_text.unwrap_or_default())),
            )
            // The bubble that describes the suggestion of the recognition.
            .child(
                div()
                    .absolute()
                    .left(px(
                        suggestion_bubble.map(|b| b.left as f32).unwrap_or(0.0) / scale,
                    ))
                    .top(px(
                        suggestion_bubble.map(|b| b.top as f32).unwrap_or(0.0) / scale,
                    ))
                    .w(px(
                        suggestion_bubble
                            .map(|b| b.width() as f32)
                            .unwrap_or(0.0)
                            / scale,
                    ))
                    .h(px(
                        suggestion_bubble
                            .map(|b| b.height() as f32)
                            .unwrap_or(0.0)
                            / scale,
                    ))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui::rgba(0x14283ce6))
                    .text_color(gpui::rgba(0xe1f4ffff))
                    .text_size(px(12.0))
                    .child(gpui::SharedString::from(
                        suggestion_label.unwrap_or_default(),
                    )),
            )
            // The tooltip of the toolbar button the mouse hovers over.
            .child(
                div()
                    .absolute()
                    .left(px(tooltip.map(|t| t.left as f32).unwrap_or(0.0) / scale))
                    .top(px(tooltip.map(|t| t.top as f32).unwrap_or(0.0) / scale))
                    .w(px(tooltip.map(|t| t.width() as f32).unwrap_or(0.0) / scale))
                    .h(px(tooltip.map(|t| t.height() as f32).unwrap_or(0.0) / scale))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui::rgba(0x26262afe))
                    .text_color(gpui::rgba(0xe1e1e8ff))
                    .text_size(px(12.0))
                    .child(gpui::SharedString::from(tooltip_text.unwrap_or_default())),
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
        CROP_WINDOW.store(hwnd, std::sync::atomic::Ordering::SeqCst);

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
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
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
    bubble: Option<CropRegion>,
    can_undo: bool,
    can_redo: bool,
    suggestion_target: Option<CropRegion>,
    suggestion_window: Option<CropRegion>,
    bright: Option<CropRegion>,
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
        // The element that was recognised stays as bright as the selection.
        let pieces = match bright {
            Some(bright) => subtract(band, bright),
            None => vec![band],
        };

        for piece in pieces {
            if piece.is_empty() {
                continue;
            }
            window.paint_quad(gpui::PaintQuad {
                bounds: Bounds {
                    origin: gpui::point(to(piece.left as f32), to(piece.top as f32)),
                    size: gpui::size(to(piece.width() as f32), to(piece.height() as f32)),
                },
                corner_radii: Corners::all(px(0.0)),
                background: veil.into(),
                border_widths: Edges::all(px(0.0)),
                border_color: gpui::rgba(0x00000000).into(),
                border_style: gpui::BorderStyle::Solid,
            });
        }
    }

    // The suggestion of the recognition: the window is drawn as a dashed
    // frame, the element (or the window) as a solid one.
    if let Some(window_rect) = suggestion_window {
        draw_dashed_frame(window, window_rect, gpui::rgba(0x0078aaff).into(), scale);
    }
    if let Some(target) = suggestion_target {
        draw_frame(window, target, gpui::rgba(0x00beffff).into(), scale, 0);
    }

    // The annotations.
    for mark in marks.iter().chain(preview.iter()) {
        paint_mark(window, mark, scale);
    }
    // The toolbar.
    paint_toolbar(window, toolbar, hover, scale, can_undo, can_redo);

    // The background of the size bubble; the text itself is an element, so
    // that it is rendered with the proper font.
    if let Some(bubble) = bubble {
        window.paint_quad(gpui::PaintQuad {
            bounds: Bounds {
                origin: gpui::point(to(bubble.left as f32), to(bubble.top as f32)),
                size: gpui::size(to(bubble.width() as f32), to(bubble.height() as f32)),
            },
            corner_radii: Corners::all(px(0.0)),
            background: gpui::rgba(0x141418e6).into(),
            border_widths: Edges::all(px(0.0)),
            border_color: gpui::rgba(0x00000000).into(),
            border_style: gpui::BorderStyle::Solid,
        });
    }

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

/// Draws a dashed outline around the rectangle.
fn draw_dashed_frame(window: &mut Window, region: CropRegion, color: gpui::Hsla, scale: f32) {
    let to = |device: f32| px(device / scale);

    // The dashes are six pixels long, with four pixels of space.
    const DASH: i32 = 6;
    const GAP: i32 = 4;

    let edges = [
        // top
        (region.left, region.top, region.right, region.top),
        // bottom
        (region.left, region.bottom - 1, region.right, region.bottom - 1),
        // left
        (region.left, region.top, region.left, region.bottom),
        // right
        (region.right - 1, region.top, region.right - 1, region.bottom),
    ];

    for (x1, y1, x2, y2) in edges {
        let horizontal = x2 > x1;
        let length = if horizontal { x2 - x1 } else { y2 - y1 };
        let mut position = 0;
        while position < length {
            let end = (position + DASH).min(length);
            let (from_x, from_y, to_x, to_y) = if horizontal {
                (x1 + position, y1, x1 + end, y1)
            } else {
                (x1, y1 + position, x1, y1 + end)
            };

            window.paint_quad(gpui::PaintQuad {
                bounds: Bounds {
                    origin: gpui::point(to(from_x as f32), to(from_y as f32)),
                    size: gpui::size(
                        to((to_x - from_x) as f32 + 1.0),
                        to((to_y - from_y) as f32 + 1.0),
                    ),
                },
                corner_radii: Corners::all(px(0.0)),
                background: color.into(),
                border_widths: Edges::all(px(0.0)),
                border_color: gpui::rgba(0x00000000).into(),
                border_style: gpui::BorderStyle::Solid,
            });

            position += DASH + GAP;
        }
    }
}

/// Paints one annotation.
///
/// The geometry comes from the same place the saved image uses, so that the
/// preview and the file cannot drift apart.
fn paint_mark(window: &mut Window, mark: &Mark, scale: f32) {
    let color = colorref_to_rgba(mark.color);
    let to = |value: f32| px(value / scale);

    let mut builder = gpui::PathBuilder::stroke(px(crate::marks::PEN_WIDTH / scale));
    for segment in crate::marks::mark_segments(*mark) {
        builder.move_to(gpui::point(to(segment.from.0), to(segment.from.1)));
        builder.line_to(gpui::point(to(segment.to.0), to(segment.to.1)));
    }

    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Paints the toolbar panel and its buttons.
fn paint_toolbar(
    window: &mut Window,
    toolbar: CropRegion,
    hover: Option<ToolButton>,
    scale: f32,
    can_undo: bool,
    can_redo: bool,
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

        // The undo and the redo button are greyed out when there is nothing to
        // undo or to redo.
        let enabled = match button {
            ToolButton::Undo => can_undo,
            ToolButton::Redo => can_redo,
            _ => true,
        };
        paint_button_icon(window, *button, bounds, scale, enabled);
    }
}

/// Paints the icon of a toolbar button.
fn paint_button_icon(
    window: &mut Window,
    button: ToolButton,
    bounds: Bounds<Pixels>,
    scale: f32,
    enabled: bool,
) {
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y);
    let right = left + f32::from(bounds.size.width);
    let bottom = top + f32::from(bounds.size.height);
    let inset = 8.0 / scale;

    // The disabled colour is the one the original app uses for the buttons
    // that cannot be used.
    let color: gpui::Hsla = match button {
        ToolButton::Arrow => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Rect => gpui::rgba(0xe0e0e8ff).into(),
        ToolButton::Undo | ToolButton::Redo => {
            if enabled {
                gpui::rgba(0xe0e0e8ff).into()
            } else {
                gpui::rgba(0x787880ff).into()
            }
        }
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
                border_color: color,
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
                border_color: color,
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
                    border_color: color,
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

/// Converts a Win32 `COLORREF` (0x00BBGGRR) to a GPUI colour.
fn colorref_to_rgba(colorref: u32) -> gpui::Rgba {
    let r = colorref & 0xFF;
    let g = (colorref >> 8) & 0xFF;
    let b = (colorref >> 16) & 0xFF;
    gpui::rgba((r << 24) | (g << 16) | (b << 8) | 0xFF)
}
