//! Picking the element under the mouse with UI Automation.
//!
//! The elements are found by walking the tree of the window that is under
//! the mouse. The element that is offered is the **smallest** one that is big
//! enough to be useful: a position is usually covered by a button and by the
//! panel around it, and the button is what the user means.

use std::ffi::c_void;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, CUIAutomation, UIA_CONTROLTYPE_ID,
};

/// The smallest width an element may have to be picked, in physical pixels.
pub const MIN_ELEMENT_WIDTH: i32 = 120;
/// The smallest height an element may have to be picked, in physical pixels.
pub const MIN_ELEMENT_HEIGHT: i32 = 60;
/// How deep the tree is walked.
const MAX_DEPTH: u32 = 24;

/// The control types that are too small to be worth picking.
///
/// The original app leaves them out, so that the panel around a button is
/// offered instead of the button itself.
const EXCLUDED_CONTROL_TYPES: [UIA_CONTROLTYPE_ID; 15] = [
    UIA_CONTROLTYPE_ID(50000), // Button
    UIA_CONTROLTYPE_ID(50003), // MenuItem
    UIA_CONTROLTYPE_ID(50002), // CheckBox
    UIA_CONTROLTYPE_ID(50008), // RadioButton
    UIA_CONTROLTYPE_ID(50004), // ComboBox
    UIA_CONTROLTYPE_ID(50005), // Edit
    UIA_CONTROLTYPE_ID(50007), // ListItem
    UIA_CONTROLTYPE_ID(50012), // SplitButton
    UIA_CONTROLTYPE_ID(50019), // Toolbar
    UIA_CONTROLTYPE_ID(50010), // Slider
    UIA_CONTROLTYPE_ID(50011), // ScrollBar
    UIA_CONTROLTYPE_ID(50013), // Spinner
    UIA_CONTROLTYPE_ID(50014), // Thumb
    UIA_CONTROLTYPE_ID(50023), // TabItem
    UIA_CONTROLTYPE_ID(50028), // TreeItem
];

/// An element of another application.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementInfo {
    /// The window the element belongs to.
    pub hwnd: isize,
    /// The rectangle of the element, in screen pixels.
    pub rect: RECT,
    /// The name of the element.
    pub name: String,
    /// The kind of the element, in Chinese.
    pub kind: String,
}

/// Picks the element under the point.
///
/// `host` is the visible area of the window; the candidates are clipped to it
/// before they are measured, so that the parts of a page that have to be
/// scrolled into view do not count.
pub fn pick_element(hwnd: isize, point: (i32, i32), host: RECT) -> Option<ElementInfo> {
    // SAFETY: the automation object is created and used on this thread only.
    unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = automation
            .ElementFromHandle(HWND(hwnd as *mut c_void))
            .ok()?;
        let walker = automation.ControlViewWalker().ok()?;

        let mut best: Option<ElementInfo> = None;
        walk(&walker, &root, point, host, 0, &mut best);
        best
    }
}

/// Walks the children of the element.
unsafe fn walk(
    walker: &windows::Win32::UI::Accessibility::IUIAutomationTreeWalker,
    element: &IUIAutomationElement,
    point: (i32, i32),
    host: RECT,
    depth: u32,
    best: &mut Option<ElementInfo>,
) {
    if depth >= MAX_DEPTH {
        return;
    }

    let Ok(mut child) = walker.GetFirstChildElement(element) else {
        return;
    };

    loop {
        if let Some(rect) = child.CurrentBoundingRectangle().ok() {
            let clipped = clip_to(rect, host);
            if super::window::contains(clipped, point) {
                if let Some(info) = describe(&child, clipped) {
                    if is_better(&info, best) {
                        *best = Some(info);
                    }
                }
                // The children may be smaller and therefore better.
                walk(walker, &child, point, host, depth + 1, best);
            }
        }

        match walker.GetNextSiblingElement(&child) {
            Ok(next) => child = next,
            Err(_) => break,
        }
    }
}

/// The information about the element, if it may be picked.
unsafe fn describe(element: &IUIAutomationElement, rect: RECT) -> Option<ElementInfo> {
    // The control type decides whether the element is too small to be
    // useful.
    let control_type = element.CurrentControlType().ok()?;
    if EXCLUDED_CONTROL_TYPES.contains(&control_type) {
        return None;
    }

    // The element has to be big enough to be worth picking.
    if rect.right - rect.left < MIN_ELEMENT_WIDTH || rect.bottom - rect.top < MIN_ELEMENT_HEIGHT {
        return None;
    }

    // Elements that are scrolled out of view are not candidates.
    if let Ok(offscreen) = element.CurrentIsOffscreen() {
        if offscreen.as_bool() {
            return None;
        }
    }

    let name = match element.CurrentName() {
        Ok(name) => name.to_string(),
        Err(_) => String::new(),
    };

    Some(ElementInfo {
        hwnd: 0,
        rect,
        name,
        kind: control_type_name(control_type).to_string(),
    })
}

/// Whether the candidate is better than the one that was found so far.
///
/// The smaller element wins; when they are the same size, the deeper one does.
pub fn is_better(candidate: &ElementInfo, best: &Option<ElementInfo>) -> bool {
    let Some(best) = best else {
        return true;
    };

    let area = |rect: &RECT| (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
    area(&candidate.rect) <= area(&best.rect)
}

/// Clips the rectangle to the visible area of the host window.
pub fn clip_to(rect: RECT, host: RECT) -> RECT {
    RECT {
        left: rect.left.max(host.left),
        top: rect.top.max(host.top),
        right: rect.right.min(host.right),
        bottom: rect.bottom.min(host.bottom),
    }
}

/// The name of the control type, in Chinese.
fn control_type_name(control_type: UIA_CONTROLTYPE_ID) -> &'static str {
    match control_type.0 {
        50000 => "按钮",
        50001 => "日历",
        50002 => "复选框",
        50003 => "菜单项",
        50004 => "组合框",
        50005 => "编辑框",
        50006 => "静态文本",
        50007 => "列表项",
        50008 => "单选按钮",
        50009 => "图片",
        50010 => "滑块",
        50011 => "滚动条",
        50012 => "拆分按钮",
        50013 => "微调框",
        50014 => "滑块手柄",
        50015 => "标题栏",
        50016 => "菜单栏",
        50017 => "菜单",
        50018 => "数据项",
        50019 => "工具栏",
        50020 => "状态栏",
        50021 => "选项卡",
        50022 => "选项卡项",
        50023 => "选项卡项",
        50024 => "文本",
        50025 => "文档",
        50026 => "分隔符",
        50027 => "进度条",
        50028 => "树项",
        50029 => "树",
        50030 => "自定义",
        50031 => "组",
        50032 => "标题",
        50033 => "帮助",
        50034 => "窗格",
        50035 => "表",
        50036 => "标题栏",
        _ => "元素",
    }
}

