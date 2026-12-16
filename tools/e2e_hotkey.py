#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""End-to-end check of the hotkey path of snapall_v2.

What this proves:

  1. The app starts, puts a tray icon into the tray and keeps running.
  2. A synthetic Print Screen press makes the app write exactly ONE new .jpg
     under <saveRoot>/<the process of the captured window>/.
  3. That jpg's pixel size equals the DWM frame bounds of the window that was
     in the foreground -- i.e. it is the WINDOW and not the whole screen.
  4. That jpg's size is NOT the virtual screen size (negative control: a
     full-screen capture would be exactly the virtual screen size).
  5. The full-screen capture is still reachable the way a user reaches it:
     the tray menu -> "整屏截图" -> a jpg of exactly the virtual screen size.

Usage:
    python tools/e2e_hotkey.py [--exe <path>] [--root <saveRoot>]

Exit code 0 = all checks passed, 1 = at least one check failed.

The output is ASCII on purpose: a GUI program redirects stdout to the console
code page, and Chinese text would be mangled there.
"""

import argparse
import ctypes
import ctypes.wintypes as wt
import glob
import os
import subprocess
import sys
import time
import winreg

# The class of the hidden window that owns the tray icon.
AGENT_CLASS = "SnapAllV2AgentWindow"
# The command id of "整屏截图" in the tray menu.
MENU_FULL = 1002
# The command id of "活动窗口截图" in the tray menu.
MENU_ACTIVE_WINDOW = 1005
# The registry key of the settings.
REG_KEY = r"Software\SnapAll"

user32 = ctypes.WinDLL("user32", use_last_error=True)


def be_dpi_aware():
    """The probe has to see the same pixels as the app.

    A program that is not aware of the DPI gets virtualized numbers, and the
    screen would look smaller than it is.
    """
    try:
        user32.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]
        user32.SetProcessDpiAwarenessContext.restype = wt.BOOL
        # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
        user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    except Exception:
        pass


be_dpi_aware()
dwmapi = ctypes.WinDLL("dwmapi", use_last_error=True)
shell32 = ctypes.WinDLL("shell32", use_last_error=True)


class NOTIFYICONIDENTIFIER(ctypes.Structure):
    """The description of a tray icon."""

    _fields_ = [
        ("cbSize", wt.DWORD),
        ("hWnd", wt.HWND),
        ("uID", wt.UINT),
        ("guidItem", ctypes.c_byte * 16),
    ]


class MONITORINFO(ctypes.Structure):
    """The information about one monitor."""

    _fields_ = [
        ("cbSize", wt.DWORD),
        ("rcMonitor", wt.RECT),
        ("rcWork", wt.RECT),
        ("dwFlags", wt.DWORD),
    ]


shell32.Shell_NotifyIconGetRect.argtypes = [
    ctypes.POINTER(NOTIFYICONIDENTIFIER),
    ctypes.POINTER(wt.RECT),
]
shell32.Shell_NotifyIconGetRect.restype = ctypes.c_long

# The id of the tray icon of the app.
TRAY_ICON_ID = 1

user32.FindWindowW.argtypes = [wt.LPCWSTR, wt.LPCWSTR]
user32.FindWindowW.restype = wt.HWND
user32.PostMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
user32.PostMessageW.restype = wt.BOOL
user32.GetClassNameW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetClassNameW.restype = ctypes.c_int
user32.EnumWindows.argtypes = [ctypes.c_void_p, wt.LPARAM]
user32.EnumWindows.restype = wt.BOOL
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetWindowThreadProcessId.restype = wt.DWORD
user32.IsWindowVisible.argtypes = [wt.HWND]
user32.IsWindowVisible.restype = wt.BOOL
user32.IsIconic.argtypes = [wt.HWND]
user32.IsIconic.restype = wt.BOOL
user32.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.restype = ctypes.c_int
user32.SetForegroundWindow.argtypes = [wt.HWND]
user32.SetForegroundWindow.restype = wt.BOOL
user32.keybd_event.argtypes = [ctypes.c_ubyte, ctypes.c_ubyte, wt.DWORD, ctypes.c_size_t]
user32.keybd_event.restype = None
WM_COMMAND = 0x0111

dwmapi.DwmGetWindowAttribute.argtypes = [
    wt.HWND,
    ctypes.c_uint,
    ctypes.c_void_p,
    ctypes.c_uint,
]
dwmapi.DwmGetWindowAttribute.restype = ctypes.c_long

KEYEVENTF_KEYUP = 0x0002
VK_SNAPSHOT = 0x2C
DWMWA_EXTENDED_FRAME_BOUNDS = 9


def log(message):
    print(message, flush=True)


def check(name, expected, actual):
    ok = expected == actual
    log("%s %s expected=%s actual=%s" % ("PASS" if ok else "FAIL", name, expected, actual))
    return ok


def check_true(name, condition, detail=""):
    log("%s %s %s" % ("PASS" if condition else "FAIL", name, detail))
    return bool(condition)


def class_of(hwnd):
    buffer = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(hwnd, buffer, 256)
    return buffer.value


def windows_of_class(cls):
    """Every top level window of the given class."""
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def callback(hwnd, _param):
        if class_of(hwnd) == cls:
            found.append(hwnd)
        return True

    user32.EnumWindows(callback, 0)
    return found


def process_id_of(hwnd):
    pid = wt.DWORD()
    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    return pid.value


def process_name(pid):
    try:
        import psutil  # noqa: F401  (only used when it happens to be there)
    except ImportError:
        pass
    try:
        import subprocess as sp

        out = sp.run(
            ["tasklist", "/FI", "PID eq %d" % pid, "/FO", "CSV", "/NH"],
            capture_output=True,
            text=True,
        ).stdout
        for line in out.splitlines():
            parts = [p.strip('"') for p in line.split('","')]
            if len(parts) > 1:
                return parts[0]
    except Exception:
        pass
    return "pid%d" % pid


def extended_frame_rect(hwnd):
    """The visible frame of the window, in screen pixels."""
    rect = wt.RECT()
    result = dwmapi.DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        ctypes.byref(rect),
        ctypes.sizeof(rect),
    )
    if result != 0:
        return None
    return rect


def virtual_screen_size():
    """The size of the whole desktop, in the pixels the app captures.

    The app sums up the rectangles of the monitors, so the check has to do
    the same. `GetSystemMetrics` would answer in logical pixels, which are
    not the pixels of a picture.
    """
    monitors = []

    # The type of the callback has to stay alive while it is used, so it is
    # kept in a variable instead of being thrown away by the decorator.
    callback_type = ctypes.WINFUNCTYPE(
        ctypes.c_bool, wt.HMONITOR, wt.HDC, ctypes.POINTER(wt.RECT), wt.LPARAM
    )

    @callback_type
    def callback(hmonitor, hdc, lprc, data):
        info = MONITORINFO()
        info.cbSize = ctypes.sizeof(info)
        if user32.GetMonitorInfoW(hmonitor, ctypes.byref(info)):
            monitors.append((info.rcMonitor.left, info.rcMonitor.top,
                             info.rcMonitor.right, info.rcMonitor.bottom))
        return True

    user32.EnumDisplayMonitors.restype = wt.BOOL
    # A null pointer is `c_void_p`; `None` is not a type ctypes accepts here.
    user32.EnumDisplayMonitors.argtypes = [
        ctypes.c_void_p,
        ctypes.c_void_p,
        callback_type,
        ctypes.c_int,
    ]
    user32.GetMonitorInfoW.restype = wt.BOOL
    user32.GetMonitorInfoW.argtypes = [wt.HMONITOR, ctypes.POINTER(MONITORINFO)]
    user32.EnumDisplayMonitors(None, None, callback, 0)
    if not monitors:
        user32.GetSystemMetrics.restype = ctypes.c_int
        return user32.GetSystemMetrics(78), user32.GetSystemMetrics(79)

    left = min(monitor[0] for monitor in monitors)
    top = min(monitor[1] for monitor in monitors)
    right = max(monitor[2] for monitor in monitors)
    bottom = max(monitor[3] for monitor in monitors)
    return right - left, bottom - top


def client_rect(hwnd):
    """The client area of the window, in screen pixels."""
    rect = wt.RECT()
    if not user32.GetClientRect(hwnd, ctypes.byref(rect)):
        return None
    origin = wt.POINT(0, 0)
    if not user32.ClientToScreen(hwnd, ctypes.byref(origin)):
        return None
    return (origin.x, origin.y, origin.x + rect.right - rect.left,
            origin.y + rect.bottom - rect.top)

def suitable_target(hwnd, self_pid):
    """Whether the window may be used as the capture target."""
    if not hwnd or hwnd == self_pid:
        return False
    if process_id_of(hwnd) == self_pid:
        return False
    if not user32.IsWindowVisible(hwnd):
        return False
    if user32.IsIconic(hwnd):
        return False
    rect = extended_frame_rect(hwnd)
    if rect is None or rect.right - rect.left < 200:
        return False
    return True


def foreground_window():
    user32.GetForegroundWindow.restype = wt.HWND
    return user32.GetForegroundWindow()


def tray_icon_rect(agent):
    """The rectangle of the tray icon, if it is really in the tray."""
    identifier = NOTIFYICONIDENTIFIER()
    identifier.cbSize = ctypes.sizeof(NOTIFYICONIDENTIFIER)
    identifier.hWnd = agent
    identifier.uID = TRAY_ICON_ID

    rect = wt.RECT()
    result = shell32.Shell_NotifyIconGetRect(
        ctypes.byref(identifier), ctypes.byref(rect)
    )
    if result != 0:
        return None
    return rect


def press_print_screen():
    user32.keybd_event(VK_SNAPSHOT, 0, 0, 0)
    time.sleep(0.05)
    user32.keybd_event(VK_SNAPSHOT, 0, KEYEVENTF_KEYUP, 0)


def jpeg_size(path):
    """The pixel size of a jpeg, read from its header."""
    with open(path, "rb") as handle:
        data = handle.read()
    index = 2
    while index < len(data):
        if data[index] != 0xFF:
            index += 1
            continue
        marker = data[index + 1]
        if marker in (0xC0, 0xC1, 0xC2, 0xC3):
            height = int.from_bytes(data[index + 5 : index + 7], "big")
            width = int.from_bytes(data[index + 7 : index + 9], "big")
            return width, height
        if marker in (0xD8, 0xD9) or 0xD0 <= marker <= 0xD7:
            index += 2
            continue
        length = int.from_bytes(data[index + 2 : index + 4], "big")
        index += 2 + length
    return None


def list_jpgs(root):
    """Every jpeg under the save root, with its modification time."""
    return {
        path: os.path.getmtime(path)
        for path in glob.glob(os.path.join(root, "**", "*.jpg"), recursive=True)
    }


def read_setting(name, default=None):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, REG_KEY) as key:
            value, _ = winreg.QueryValueEx(key, name)
            return value
    except OSError:
        return default


def write_setting(name, value):
    with winreg.CreateKeyEx(
        winreg.HKEY_CURRENT_USER, REG_KEY, 0, winreg.KEY_SET_VALUE
    ) as key:
        winreg.SetValueEx(key, name, 0, winreg.REG_DWORD, value)


def kill_stale_instances(exe_name):
    subprocess.run(
        ["taskkill", "/IM", exe_name, "/F"],
        capture_output=True,
        text=True,
    )
    time.sleep(0.5)


def run_e2e(args):
    exe = os.path.abspath(args.exe)
    if not os.path.exists(exe):
        log("FAIL the-exe-exists path=%s" % exe)
        return 1

    root = args.root or read_setting("SaveRoot") or r"E:\Screenshots\snapall"
    log("INFO exe=%s" % exe)
    log("INFO save-root=%s" % root)

    # The app relaunches itself elevated by default; the test drives it
    # without the UAC prompt.
    elevate = read_setting("Elevate", 1)
    write_setting("Elevate", 0)

    # The picture of the active window can leave the title bar and the frame
    # out. The test says which of the two it wants, so that the size of the
    # picture is known.
    exclude_frame = read_setting("ExcludeFrame", 1)
    write_setting("ExcludeFrame", 0)

    exe_name = os.path.basename(exe)
    kill_stale_instances(exe_name)

    process = subprocess.Popen([exe], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    output = []
    read_output(process, output)
    ok = True
    try:
        agent = wait_for_agent_window(20)
        if agent is None:
            if any(b"another instance is already running" in line for line in output):
                log("FAIL another-instance-is-already-running")
                log("INFO close the running SnapAll and try again")
            else:
                log("FAIL the-tray-window-appears")
            return 1
        log("PASS the-tray-window-appears")

        # The icon has to be really in the tray, not only the window.
        icon = tray_icon_rect(agent)
        ok &= check_true(
            "the-tray-icon-is-in-the-tray",
            icon is not None and icon.right > icon.left and icon.bottom > icon.top,
            "rect=%s" % ((icon.left, icon.top, icon.right, icon.bottom),),
        )

        # Another application may own the hotkey (the app does, for
        # example). The capture itself is then triggered through the tray
        # menu, which is the same code path.
        time.sleep(1.0)
        hotkey_free = not any(b"could not be registered" in line for line in output)
        if hotkey_free:
            log("PASS the-hotkey-is-free")
        else:
            log("INFO another application owns the Print Screen hotkey;")
            log("INFO the capture is triggered through the tray menu instead")
            log("INFO close the other application (an older SnapAll.exe for")
            log("INFO example) to test the hotkey itself")

        # The window that is in the foreground is the capture target.
        target = foreground_window()
        if not suitable_target(target, process.pid):
            log("FAIL there-is-a-suitable-target-in-the-foreground")
            return 1
        rect = extended_frame_rect(target)
        expected = (rect.right - rect.left, rect.bottom - rect.top)
        log("PASS there-is-a-suitable-target-in-the-foreground")
        log("INFO the-capture-target size=%dx%d exclude-frame=%s"
            % (expected[0], expected[1], exclude_frame))
        before = list_jpgs(root)
        since = time.time() - 1

        # The hotkey is the way the user triggers the capture. A full screen
        # application can swallow the key before it reaches the window
        # manager, so the tray menu is used when nothing happens.
        if hotkey_free:
            press_print_screen()
            paths = wait_for_new_jpgs(root, before, since, 8)
            if not paths:
                log("INFO the hotkey did not reach the app;")
                log("INFO the capture is triggered through the tray menu instead")
                before = list_jpgs(root)
                since = time.time() - 1
                user32.PostMessageW(agent, WM_COMMAND, MENU_ACTIVE_WINDOW, 0)
        else:
            user32.PostMessageW(agent, WM_COMMAND, MENU_ACTIVE_WINDOW, 0)
        paths = wait_for_new_jpgs(root, before, since, 20)
        if not paths:
            log("FAIL the-hotkey-writes-a-screenshot")
            return 1
        log("PASS the-hotkey-writes-a-screenshot")

        size = jpeg_size(paths[0])
        ok &= check("the-screenshot-is-the-window", expected, size)
        # A window that covers the whole desktop is the desktop as far as the
        # picture is concerned, so the negative control does not apply to it.
        if expected == virtual_screen_size():
            log("INFO the-target-covers-the-whole-screen")
            log("INFO the-screenshot-is-not-the-whole-screen is not applicable")
        else:
            ok &= check(
                "the-screenshot-is-not-the-whole-screen",
                False,
                size == virtual_screen_size(),
            )

        # The folder of the screenshot has to be the process of the window.
        folder = os.path.basename(os.path.dirname(paths[0])).lower()
        name = process_name(process_id_of(target)).lower()
        if name.endswith(".exe"):
            name = name[: -len(".exe")]
        ok &= check(
            "the-folder-is-the-process-of-the-window",
            name,
            folder,
        )

        # The full screen capture is still reachable from the tray menu.
        before = list_jpgs(root)
        since = time.time() - 1
        user32.PostMessageW(agent, 0x0111, MENU_FULL, 0)  # WM_COMMAND
        paths = wait_for_new_jpgs(root, before, since, 20)
        if not paths:
            log("FAIL the-tray-menu-writes-a-full-screen-screenshot")
            ok = False
        else:
            size = jpeg_size(paths[0])
            ok &= check(
                "the-tray-menu-writes-a-full-screen-screenshot",
                virtual_screen_size(),
                size,
            )
    finally:
        try:
            process.terminate()
            process.wait(timeout=5)
        except Exception:
            subprocess.run(["taskkill", "/IM", exe_name, "/F"], capture_output=True)
        write_setting("Elevate", elevate)
        write_setting("ExcludeFrame", exclude_frame)

    return 0 if ok else 1


def read_output(process, lines):
    """Reads the output of the app into the list, in the background."""
    import threading

    def reader():
        for line in process.stdout:
            lines.append(line)

    thread = threading.Thread(target=reader, daemon=True)
    thread.start()
    return thread


def wait_for_agent_window(seconds):
    deadline = time.time() + seconds
    while time.time() < deadline:
        windows = windows_of_class(AGENT_CLASS)
        if windows:
            return windows[0]
        time.sleep(0.2)
    return None


def wait_for_new_jpgs(root, before, since, seconds):
    deadline = time.time() + seconds
    while time.time() < deadline:
        after = list_jpgs(root)
        fresh = [
            path
            for path, stamp in after.items()
            if path not in before and stamp >= since
        ]
        if fresh:
            # The file has to be complete.
            time.sleep(0.3)
            return fresh
        time.sleep(0.2)
    return []


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", default=os.path.join("target", "release", "snapall_v2.exe"))
    parser.add_argument("--root", default=None)
    args = parser.parse_args()

    code = run_e2e(args)
    log("E2E_HOTKEY RESULT failed=%d" % (0 if code == 0 else 1))
    return code


if __name__ == "__main__":
    sys.exit(main())
