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
    UIA_ButtonControlTypeId, UIA_CalendarControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_CustomControlTypeId, UIA_DataGridControlTypeId,
    UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_GroupControlTypeId, UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId, UIA_MenuControlTypeId,
    UIA_MenuItemControlTypeId, UIA_PaneControlTypeId, UIA_ProgressBarControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId, UIA_SeparatorControlTypeId,
    UIA_SliderControlTypeId, UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId,
    UIA_StatusBarControlTypeId, UIA_TabControlTypeId, UIA_TabItemControlTypeId,
    UIA_TableControlTypeId, UIA_TextControlTypeId, UIA_ThumbControlTypeId,
    UIA_TitleBarControlTypeId, UIA_ToolBarControlTypeId, UIA_ToolTipControlTypeId,
    UIA_TreeControlTypeId, UIA_TreeItemControlTypeId, UIA_WindowControlTypeId,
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
    UIA_ButtonControlTypeId,
    UIA_MenuItemControlTypeId,
    UIA_CheckBoxControlTypeId,
    UIA_RadioButtonControlTypeId,
    UIA_ComboBoxControlTypeId,
    UIA_EditControlTypeId,
    UIA_ListItemControlTypeId,
    UIA_SplitButtonControlTypeId,
    UIA_ToolBarControlTypeId,
    UIA_SliderControlTypeId,
    UIA_ScrollBarControlTypeId,
    UIA_SpinnerControlTypeId,
    UIA_ThumbControlTypeId,
    UIA_TabItemControlTypeId,
    UIA_TreeItemControlTypeId,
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

/// The elements of a window, for the diagnostics.
pub fn tree(hwnd: isize, _max_depth: u32) -> Vec<String> {
    let mut lines = Vec::new();

    // SAFETY: the automation object is created and used on this thread only.
    unsafe {
        let automation: IUIAutomation = match CoCreateInstance(
            &CUIAutomation,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(automation) => automation,
            Err(error) => {
                lines.push(format!("the automation object could not be created: {error}"));
                return lines;
            }
        };

        let Ok(root) = automation.ElementFromHandle(HWND(hwnd as *mut c_void)) else {
            lines.push("the root element could not be read".to_string());
            return lines;
        };
        lines.push(format!(
            "root name={:?} type={:?} rect={:?}",
            root.CurrentName().map(|name| name.to_string()).ok(),
            root.CurrentControlType().map(|kind| kind.0).ok(),
            root.CurrentBoundingRectangle().ok()
        ));

        let Ok(walker) = automation.ControlViewWalker() else {
            lines.push("the tree walker could not be created".to_string());
            return lines;
        };

        let mut child = match walker.GetFirstChildElement(&root) {
            Ok(child) => child,
            Err(_) => {
                lines.push("the root has no children".to_string());
                return lines;
            }
        };
        let mut count = 0;
        loop {
            count += 1;
            lines.push(format!(
                "  child name={:?} type={:?} rect={:?}",
                child.CurrentName().map(|name| name.to_string()).ok(),
                child.CurrentControlType().map(|kind| kind.0).ok(),
                child.CurrentBoundingRectangle().ok()
            ));
            if count > 8 {
                break;
            }
            match walker.GetNextSiblingElement(&child) {
                Ok(next) => child = next,
                Err(_) => break,
            }
        }
    }

    lines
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
    if control_type == UIA_ButtonControlTypeId {
        "按钮"
    } else if control_type == UIA_CalendarControlTypeId {
        "日历"
    } else if control_type == UIA_CheckBoxControlTypeId {
        "复选框"
    } else if control_type == UIA_ComboBoxControlTypeId {
        "组合框"
    } else if control_type == UIA_CustomControlTypeId {
        "自定义"
    } else if control_type == UIA_DataGridControlTypeId {
        "数据表格"
    } else if control_type == UIA_DataItemControlTypeId {
        "数据项"
    } else if control_type == UIA_DocumentControlTypeId {
        "文档"
    } else if control_type == UIA_EditControlTypeId {
        "编辑框"
    } else if control_type == UIA_GroupControlTypeId {
        "组"
    } else if control_type == UIA_HeaderControlTypeId {
        "标题"
    } else if control_type == UIA_HeaderItemControlTypeId {
        "标题项"
    } else if control_type == UIA_HyperlinkControlTypeId {
        "链接"
    } else if control_type == UIA_ImageControlTypeId {
        "图片"
    } else if control_type == UIA_ListControlTypeId {
        "列表"
    } else if control_type == UIA_ListItemControlTypeId {
        "列表项"
    } else if control_type == UIA_MenuBarControlTypeId {
        "菜单栏"
    } else if control_type == UIA_MenuControlTypeId {
        "菜单"
    } else if control_type == UIA_MenuItemControlTypeId {
        "菜单项"
    } else if control_type == UIA_PaneControlTypeId {
        "面板"
    } else if control_type == UIA_ProgressBarControlTypeId {
        "进度条"
    } else if control_type == UIA_RadioButtonControlTypeId {
        "单选按钮"
    } else if control_type == UIA_ScrollBarControlTypeId {
        "滚动条"
    } else if control_type == UIA_SeparatorControlTypeId {
        "分隔符"
    } else if control_type == UIA_SliderControlTypeId {
        "滑块"
    } else if control_type == UIA_SpinnerControlTypeId {
        "微调框"
    } else if control_type == UIA_SplitButtonControlTypeId {
        "拆分按钮"
    } else if control_type == UIA_StatusBarControlTypeId {
        "状态栏"
    } else if control_type == UIA_TabControlTypeId {
        "选项卡"
    } else if control_type == UIA_TabItemControlTypeId {
        "选项卡项"
    } else if control_type == UIA_TableControlTypeId {
        "表格"
    } else if control_type == UIA_TextControlTypeId {
        "文本"
    } else if control_type == UIA_ThumbControlTypeId {
        "滑块手柄"
    } else if control_type == UIA_TitleBarControlTypeId {
        "标题栏"
    } else if control_type == UIA_ToolBarControlTypeId {
        "工具栏"
    } else if control_type == UIA_ToolTipControlTypeId {
        "提示"
    } else if control_type == UIA_TreeControlTypeId {
        "树"
    } else if control_type == UIA_TreeItemControlTypeId {
        "树项"
    } else if control_type == UIA_WindowControlTypeId {
        "窗口"
    } else {
        "元素"
    }
}

