//! The GPUI colour picker.
//!
//! The cropper's colour button opens this small window instead of the Win32
//! common colour dialog. The palette is the classic Windows colour grid and
//! the hex field accepts any custom colour.

use crate::ui::text_field::TextField;
use gpui::{
    div, px, rgb, size, white, App, AppContext, Bounds, Context, CursorStyle, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, TaskExt, TitlebarOptions, Window,
    WindowBounds, WindowKind, WindowOptions,
};

/// The classic 48-colour Windows palette, as 0xRRGGBB values.
pub(crate) const PALETTE: [u32; 48] = [
    0x000000, 0x808080, 0x800000, 0x808000, 0x008000, 0x008080, 0x000080, 0x800080, 0xFFFFFF,
    0xC0C0C0, 0xFF0000, 0xFFFF00, 0x00FF00, 0x00FFFF, 0x0000FF, 0xFF00FF, 0xFF8080, 0xFF8040,
    0xFFFF80, 0x80FF80, 0x80FFFF, 0x8080FF, 0xFF80FF, 0xFF80C0, 0x400000, 0x404000, 0x004000,
    0x004040, 0x000040, 0x400040, 0x804000, 0x800040, 0x00FF80, 0x80FF00, 0x40FF00, 0x00FF40,
    0xFF8000, 0xFF0080, 0x8000FF, 0x4000FF, 0x008040, 0x004080, 0x408000, 0x800080, 0x8000C0,
    0xC00080, 0x8000FF, 0x400080,
];

const WINDOW_BG: u32 = 0xF3F3F3;
const TEXT: u32 = 0x1F1F1F;
const BORDER: u32 = 0xCCCCCC;
const ACCENT: u32 = 0x0067C0;
const BUTTON_BG: u32 = 0xFBFBFB;
const BUTTON_HOVER: u32 = 0xF0F0F0;
const BUTTON_ACTIVE: u32 = 0xE5E5E5;

/// Converts a Win32 `COLORREF` (0x00BBGGRR) into 0xRRGGBB.
pub(crate) fn colorref_to_rgb(colorref: u32) -> u32 {
    let r = colorref & 0xFF;
    let g = (colorref >> 8) & 0xFF;
    let b = (colorref >> 16) & 0xFF;
    (r << 16) | (g << 8) | b
}

/// Converts 0xRRGGBB into a Win32 `COLORREF` (0x00BBGGRR).
pub(crate) fn rgb_to_colorref(rgb: u32) -> u32 {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    r | (g << 8) | (b << 16)
}

/// The GPUI colour of a `COLORREF`.
pub(crate) fn colorref_to_gpui(colorref: u32) -> gpui::Rgba {
    gpui::rgb(colorref_to_rgb(colorref))
}

/// Formats a `COLORREF` as `#RRGGBB`.
pub(crate) fn format_hex(colorref: u32) -> String {
    let rgb = colorref_to_rgb(colorref);
    format!(
        "#{:02X}{:02X}{:02X}",
        (rgb >> 16) & 0xFF,
        (rgb >> 8) & 0xFF,
        rgb & 0xFF
    )
}

/// Parses `#RRGGBB` or `RRGGBB` into a `COLORREF`.
pub(crate) fn parse_hex(text: &str) -> Option<u32> {
    let text = text.trim().trim_start_matches('#');
    if text.len() != 6 || !text.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    let r = u32::from_str_radix(&text[0..2], 16).ok()?;
    let g = u32::from_str_radix(&text[2..4], 16).ok()?;
    let b = u32::from_str_radix(&text[4..6], 16).ok()?;
    Some(r | (g << 8) | (b << 16))
}

/// Opens the colour picker window.
///
/// `on_pick` is called with the chosen `COLORREF`, or with `None` when the
/// user cancels.
pub fn open(cx: &mut App, initial: u32, on_pick: impl FnOnce(&mut App, Option<u32>) + 'static) {
    let bounds = Bounds::centered(None, size(px(356.0), px(392.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("选择颜色".into()),
            ..Default::default()
        }),
        is_resizable: false,
        kind: WindowKind::Dialog,
        ..Default::default()
    };

    let _ = options;
    cx.open_window(options, move |window, cx| {
        let _ = window;
        cx.new(|cx| {
            let focus = cx.focus_handle();
            let hex = TextField::with_text(format_hex(initial), cx);
            Cx {
                color: initial,
                hex,
                focus,
                error: None,
                on_pick: Some(Box::new(on_pick)),
                first_frame: true,
            }
        })
    })
    .detach_and_log_err(cx);
}

/// The callback invoked when the colour picker closes.
type OnPick = Box<dyn FnOnce(&mut App, Option<u32>)>;

/// The state of the colour picker window.
struct Cx {
    color: u32,
    hex: TextField,
    focus: FocusHandle,
    error: Option<String>,
    on_pick: Option<OnPick>,
    first_frame: bool,
}

impl Cx {
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.cancel(window, cx);
            return;
        }
        if key == "enter" {
            self.confirm(window, cx);
            return;
        }
        if self.hex.focus.is_focused(window) {
            self.hex.handle_key(
                &event.keystroke,
                cx,
                |ch| ch.is_ascii_hexdigit() || ch == '#',
                7,
            );
            self.error = None;
            cx.notify();
        }
    }

    fn pick_swatch(&mut self, rgb_value: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.color = rgb_to_colorref(rgb_value);
        self.hex.set_text(format_hex(self.color));
        self.error = None;
        self.hex.focus.focus(window, cx);
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match parse_hex(&self.hex.text) {
            Some(color) => {
                self.color = color;
                self.finish(Some(color), window, cx);
            }
            None => {
                self.error = Some("请输入有效的颜色值，例如 #RRGGBB。".to_string());
                cx.notify();
            }
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(None, window, cx);
    }

    fn finish(&mut self, picked: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(callback) = self.on_pick.take() {
            callback(cx, picked);
        }
        window.remove_window();
    }
}

impl Render for Cx {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.first_frame {
            self.first_frame = false;
            self.hex.focus.focus(window, cx);
        }

        let hex_focused = self.hex.focus.is_focused(window);
        let root = div()
            .id("snapall-color-picker")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .bg(rgb(WINDOW_BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.0))
            .font_family("Microsoft YaHei UI")
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(64.0))
                            .h(px(34.0))
                            .rounded(px(3.0))
                            .border_1()
                            .border_color(rgb(0x7A7A7A))
                            .bg(colorref_to_gpui(self.color)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child("当前颜色")
                            .child(
                                div()
                                    .text_color(rgb(0x606060))
                                    .child(SharedString::from(format_hex(self.color))),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(4.0))
                    .w(px(316.0))
                    .children(PALETTE.iter().enumerate().map(|(index, value)| {
                        let value = *value;
                        let selected = colorref_to_rgb(self.color) == value;
                        div()
                            .id(SharedString::from(format!("swatch-{index}")))
                            .w(px(35.5))
                            .h(px(24.0))
                            .rounded(px(2.0))
                            .border_1()
                            .border_color(if selected { rgb(ACCENT) } else { rgb(0x9A9A9A) })
                            .bg(rgb(value))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.pick_swatch(value, window, cx);
                            }))
                            .into_any_element()
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().w(px(72.0)).child("颜色值："))
                    .child(
                        div()
                            .id("color-hex")
                            .track_focus(&self.hex.focus)
                            .flex()
                            .items_center()
                            .flex_1()
                            .h(px(26.0))
                            .px(px(7.0))
                            .bg(white())
                            .border_1()
                            .border_color(if hex_focused {
                                rgb(ACCENT)
                            } else {
                                rgb(BORDER)
                            })
                            .rounded(px(3.0))
                            .cursor(CursorStyle::IBeam)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, window, cx| {
                                    this.hex.focus.focus(window, cx);
                                    cx.notify();
                                }),
                            )
                            .child(SharedString::from(self.hex.text.clone())),
                    ),
            )
            .child(
                div()
                    .h(px(18.0))
                    .text_color(rgb(0xC42B1C))
                    .child(SharedString::from(self.error.clone().unwrap_or_default())),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .mt(px(2.0))
                    .child(
                        dialog_button(
                            "color-ok",
                            "确定",
                            true,
                            cx.listener(|this, _event, window, cx| this.confirm(window, cx)),
                        )
                        .into_any_element(),
                    )
                    .child(
                        dialog_button(
                            "color-cancel",
                            "取消",
                            false,
                            cx.listener(|this, _event, window, cx| this.cancel(window, cx)),
                        )
                        .into_any_element(),
                    ),
            );

        root
    }
}

fn dialog_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(28.0))
        .w(px(78.0))
        .border_1()
        .border_color(if primary { rgb(ACCENT) } else { rgb(BORDER) })
        .rounded(px(4.0))
        .bg(rgb(BUTTON_BG))
        .text_size(px(13.0))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(BUTTON_HOVER)))
        .active(|style| style.bg(rgb(BUTTON_ACTIVE)))
        .on_click(listener)
        .child(label)
}
