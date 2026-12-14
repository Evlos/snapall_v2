//! Picking the element under the mouse with UI Automation.
//!
//! The tree of the window is walked in the **raw view**: every element of the
//! tree is visited, not only the ones that are controls. The browser is the
//! reason: its page is one big element that is not a control at all, and it
//! would never show up in the control view.
//!
//! The element that is offered is the **smallest** one that is big enough to
//! be useful: a position is usually covered by a button and by the panel
//! around it, and the button is what the user means.

use std::ffi::c_void;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCondition, IUIAutomationElement, CUIAutomation, TreeScope_Children,
    UIA_CONTROLTYPE_ID, UIA_ButtonControlTypeId, UIA_CalendarControlTypeId, UIA_CheckBoxControlTypeId,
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

/// The window classes of the browsers.
///
/// Chromium (Chrome, Edge, and every application that embeds a web view),
/// Firefox and the old Edge.
const BROWSER_CLASSES: [&str; 3] = [
    "Chrome_WidgetWin",
    "Edge_WidgetWin",
    "MozillaWindowClass",
];

/// The kind of the content area of an ordinary application.
const CONTENT_AREA: &str = "内容区域";

/// The control types that are too small to be worth picking.
///
/// The original app leaves them out, so that the panel around a button is
/// offered instead of the button itself.
///
/// The title bar is in there as well: it belongs to the window, not to the
/// content of the application. The cursor on the title bar gives the window.
const EXCLUDED_CONTROL_TYPES: [UIA_CONTROLTYPE_ID; 16] = [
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
    UIA_TitleBarControlTypeId,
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

/// An element that was found while walking the tree.
///
/// The depth is part of the comparison: when two elements are the same size,
/// the one that is deeper in the tree is the more specific one.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementCandidate {
    /// The rectangle of the element, in screen pixels.
    pub rect: RECT,
    /// How deep in the tree the element was found.
    pub depth: u32,
}

/// An element that was found while walking the tree.
struct Found {
    /// The rectangle of the element, in screen pixels.
    rect: RECT,
    /// How deep in the tree the element was found.
    depth: u32,
    /// The kind of the element.
    control_type: UIA_CONTROLTYPE_ID,
    /// The name of the element.
    name: String,
}

/// Picks the element under the point.
///
/// `host` is the visible area of the window; the candidates are clipped to it
/// before they are measured, so that the parts of a page that have to be
/// scrolled into view do not count.
pub fn pick_element(hwnd: isize, point: (i32, i32), host: RECT) -> Option<ElementInfo> {
    let window = HWND(hwnd as *mut c_void);

    // A window without a title bar has no frame around its content: the
    // whole window is the content, so there is nothing to pick inside it and
    // the window itself is the answer.
    if !has_title_bar(hwnd) {
        return None;
    }

    // An ordinary application: its content is the window without the title
    // bar, and that is what is offered. The cursor on the title bar is not
    // in the content, so there the window itself is the answer.
    if !is_browser(hwnd) {
        let rect = crate::win::window::client_bounds(window)?;
        if !super::window::contains(rect, point) {
            return None;
        }
        return Some(ElementInfo {
            hwnd,
            rect,
            // The name of the window is added by the caller: it knows the
            // title, this side does not have to ask the other application
            // for it a second time.
            name: String::new(),
            kind: CONTENT_AREA.to_string(),
        });
    }

    // A browser: the web page is one block. The innards of the page (the
    // text blocks, the table cells) are exposed as elements as well, and
    // they are smaller than the page, so the "smallest wins" rule would pick
    // them instead of the page. The original app gives the page as one
    // block.
    //
    // SAFETY: the automation object is created and used on this thread only.
    unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = automation.ElementFromHandle(window).ok()?;
        let condition = automation.CreateTrueCondition().ok()?;

        let mut found = Vec::new();
        walk(&root, &condition, point, 0, &mut found);

        // The smallest element that is big enough wins. The area is measured
        // on the part that is really visible, so a page that has to be
        // scrolled does not count as a big element.
        let mut best: Option<(ElementCandidate, ElementInfo)> = None;
        for element in found {
            // The element has to be visible in the window: the part of a page
            // that has to be scrolled into view does not count.
            let Some(clipped) = clip_to(element.rect, host) else {
                continue;
            };
            // The element has to stay under the cursor: the coordinates of
            // the tree and of the window are not always the same space.
            if !super::window::contains(clipped, point) {
                continue;
            }
            if !is_pickable(clipped, element.control_type) {
                continue;
            }

            let candidate = ElementCandidate {
                rect: clipped,
                depth: element.depth,
            };
            let info = ElementInfo {
                hwnd,
                rect: clipped,
                name: element.name,
                kind: control_type_name(element.control_type).to_string(),
            };

            match &best {
                Some((current, _)) if !is_better(&candidate, current) => {}
                _ => best = Some((candidate, info)),
            }
        }

        best.map(|(_, info)| info)
    }
}

/// Walks the children of the element.
///
/// The children are the ones of the **raw** view, so that the elements that
/// are not controls (the page of a browser, for example) are found as well.
///
/// The walk is pruned: a subtree whose rectangle does not hold the cursor
/// cannot contain the element under the cursor. A subtree whose rectangle is
/// unknown is walked anyway: some applications do not report a rectangle for
/// the nodes between the window and the element.
unsafe fn walk(
    element: &IUIAutomationElement,
    condition: &IUIAutomationCondition,
    point: (i32, i32),
    depth: u32,
    out: &mut Vec<Found>,
) {
    if depth > MAX_DEPTH {
        return;
    }

    let Ok(children) = element.FindAll(TreeScope_Children, condition) else {
        return;
    };
    let Ok(count) = children.Length() else {
        return;
    };

    for index in 0..count {
        let Ok(child) = children.GetElement(index) else {
            continue;
        };

        let rect = child.CurrentBoundingRectangle().unwrap_or_default();
        let has_rect = rect.right > rect.left && rect.bottom > rect.top;
        let holds = has_rect && super::window::contains(rect, point);
        let control_type = child.CurrentControlType().unwrap_or_default();

        if holds {
            out.push(Found {
                rect,
                depth: depth + 1,
                control_type,
                name: child.CurrentName().map(|name| name.to_string()).unwrap_or_default(),
            });

            // The web page is one block: the page's innards are not walked,
            // so that the page itself is the element that is offered.
            if control_type == UIA_DocumentControlTypeId {
                continue;
            }
        }

        if holds || !has_rect {
            walk(&child, condition, point, depth + 1, out);
        }
    }
}

/// Whether the window belongs to a browser.
///
/// The class name is enough: Chromium (Chrome, Edge, and every application
/// that embeds a web view), Firefox and the old Edge all have their own.
fn is_browser(hwnd: isize) -> bool {
    let mut buffer = [0u16; 256];
    // SAFETY: the buffer is a valid out-parameter of the right size.
    let length = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetClassNameW(
            HWND(hwnd as *mut c_void),
            &mut buffer,
        )
    };
    if length == 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buffer[..length as usize]);
    is_browser_class(&class)
}

/// Whether the class name belongs to a browser.
pub(crate) fn is_browser_class(class: &str) -> bool {
    BROWSER_CLASSES
        .iter()
        .any(|browser| class.starts_with(browser))
}

/// Whether the window has a title bar.
///
/// A window without one has no frame around its content: the whole window
/// is the content, so there is nothing to pick inside it and the window
/// itself is the answer.
fn has_title_bar(hwnd: isize) -> bool {
    /// `WS_CAPTION` is `WS_BORDER | WS_DLGFRAME`.
    const WS_CAPTION: u32 = 0x00C0_0000;

    // SAFETY: the handle comes from the window manager. The style is read
    // from the kernel, no message is sent to the other process.
    let style = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(
            HWND(hwnd as *mut c_void),
            windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
        )
    } as u32;
    style & WS_CAPTION == WS_CAPTION
}

/// The elements of a window, for the diagnostics.
pub fn tree(hwnd: isize, max_depth: u32) -> Vec<String> {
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

        let Ok(condition) = automation.CreateTrueCondition() else {
            lines.push("the condition could not be created".to_string());
            return lines;
        };

        let mut level = vec![root];
        for depth in 1..=max_depth {
            let mut next = Vec::new();
            for element in level {
                let Ok(children) = element.FindAll(TreeScope_Children, &condition) else {
                    continue;
                };
                let Ok(count) = children.Length() else {
                    continue;
                };
                for index in 0..count {
                    let Ok(child) = children.GetElement(index) else {
                        continue;
                    };
                    lines.push(format!(
                        "  depth={depth} name={:?} type={:?} rect={:?}",
                        child.CurrentName().map(|name| name.to_string()).ok(),
                        child.CurrentControlType().map(|kind| kind.0).ok(),
                        child.CurrentBoundingRectangle().ok()
                    ));
                    next.push(child);
                }
            }
            level = next;
            if level.is_empty() {
                break;
            }
        }
    }

    lines
}

/// Whether the candidate is the better one of the two.
///
/// The smaller element wins. When they are the same size, the one that is
/// deeper in the tree is the more specific one, and then the one that is
/// further to the left and further up.
pub fn is_better(candidate: &ElementCandidate, best: &ElementCandidate) -> bool {
    let area = |rect: &RECT| (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
    let (candidate_area, best_area) = (area(&candidate.rect), area(&best.rect));
    if candidate_area != best_area {
        return candidate_area < best_area;
    }
    if candidate.depth != best.depth {
        return candidate.depth > best.depth;
    }
    if candidate.rect.left != best.rect.left {
        return candidate.rect.left < best.rect.left;
    }
    candidate.rect.top < best.rect.top
}

/// Whether the element may be offered at all.
///
/// Too small elements are not worth picking (the user does not want a single
/// key), and the small control types are left out on purpose: the panel
/// around a button is offered instead of the button itself.
pub fn is_pickable(rect: RECT, control_type: UIA_CONTROLTYPE_ID) -> bool {
    if rect.right - rect.left < MIN_ELEMENT_WIDTH || rect.bottom - rect.top < MIN_ELEMENT_HEIGHT {
        return false;
    }
    !EXCLUDED_CONTROL_TYPES.contains(&control_type)
}

/// Clips the rectangle to the visible area of the host window.
///
/// `None` means that the element is not visible at all.
pub fn clip_to(rect: RECT, host: RECT) -> Option<RECT> {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    if host.right <= host.left || host.bottom <= host.top {
        return None;
    }

    let clipped = RECT {
        left: rect.left.max(host.left),
        top: rect.top.max(host.top),
        right: rect.right.min(host.right),
        bottom: rect.bottom.min(host.bottom),
    };
    if clipped.right <= clipped.left || clipped.bottom <= clipped.top {
        return None;
    }
    Some(clipped)
}

/// The name of the control type, in Chinese.
fn control_type_name(control_type: UIA_CONTROLTYPE_ID) -> &'static str {
    if control_type == UIA_WindowControlTypeId {
        "窗口"
    } else if control_type == UIA_DocumentControlTypeId {
        "文档"
    } else if control_type == UIA_PaneControlTypeId {
        "面板"
    } else if control_type == UIA_GroupControlTypeId {
        "分组"
    } else if control_type == UIA_TabControlTypeId {
        "选项卡"
    } else if control_type == UIA_TabItemControlTypeId {
        "选项卡页"
    } else if control_type == UIA_ListControlTypeId {
        "列表"
    } else if control_type == UIA_ListItemControlTypeId {
        "列表项"
    } else if control_type == UIA_TreeControlTypeId {
        "树"
    } else if control_type == UIA_TreeItemControlTypeId {
        "树节点"
    } else if control_type == UIA_TextControlTypeId {
        "文本"
    } else if control_type == UIA_ImageControlTypeId {
        "图片"
    } else if control_type == UIA_HyperlinkControlTypeId {
        "链接"
    } else if control_type == UIA_CustomControlTypeId {
        "内容区域"
    } else if control_type == UIA_TitleBarControlTypeId {
        "标题栏"
    } else if control_type == UIA_StatusBarControlTypeId {
        "状态栏"
    } else if control_type == UIA_MenuBarControlTypeId {
        "菜单栏"
    } else if control_type == UIA_MenuControlTypeId {
        "菜单"
    } else if control_type == UIA_MenuItemControlTypeId {
        "菜单项"
    } else if control_type == UIA_ButtonControlTypeId {
        "按钮"
    } else if control_type == UIA_CheckBoxControlTypeId {
        "复选框"
    } else if control_type == UIA_RadioButtonControlTypeId {
        "单选框"
    } else if control_type == UIA_ComboBoxControlTypeId {
        "下拉框"
    } else if control_type == UIA_EditControlTypeId {
        "输入框"
    } else if control_type == UIA_ToolBarControlTypeId {
        "工具栏"
    } else if control_type == UIA_SliderControlTypeId {
        "滑块"
    } else if control_type == UIA_ScrollBarControlTypeId {
        "滚动条"
    } else if control_type == UIA_SpinnerControlTypeId {
        "微调框"
    } else if control_type == UIA_ThumbControlTypeId {
        "滑块手柄"
    } else if control_type == UIA_SplitButtonControlTypeId {
        "拆分按钮"
    } else if control_type == UIA_ProgressBarControlTypeId {
        "进度条"
    } else if control_type == UIA_DataGridControlTypeId {
        "数据表"
    } else if control_type == UIA_DataItemControlTypeId {
        "数据项"
    } else if control_type == UIA_CalendarControlTypeId {
        "日历"
    } else if control_type == UIA_ToolTipControlTypeId {
        "提示"
    } else if control_type == UIA_HeaderControlTypeId {
        "标题"
    } else if control_type == UIA_HeaderItemControlTypeId {
        "标题项"
    } else if control_type == UIA_TableControlTypeId {
        "表格"
    } else if control_type == UIA_SeparatorControlTypeId {
        "分隔符"
    } else {
        "元素"
    }
}
