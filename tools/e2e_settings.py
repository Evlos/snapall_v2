#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""End-to-end check of the settings window of snapall_v2.

What this proves:

  1. The app starts and keeps running with a tray icon.
  2. The GPUI settings window opens from the tray menu with the caption "设置".
  3. Clicking the region-hotkey field and pressing Ctrl+F9 records the shortcut.
  4. Confirming with Enter writes the settings to the registry and closes the window.
  5. Cancelling with Esc changes nothing.
  6. The app is still alive at the end.

The settings window is drawn by GPUI rather than by Win32 common controls, so
there are no child window handles to inspect. The script drives the window the
way a user does: a click on the hotkey field (at its layout position) and real
key presses for the shortcut and for Enter/Esc.

Usage:
    python tools/e2e_settings.py [--exe <path>]

Exit code 0 = all checks passed, 1 = at least one check failed.
"""

import argparse
import ctypes
import ctypes.wintypes as wt
import os
import subprocess
import time
import winreg

AGENT_CLASS = "SnapAllV2AgentWindow"
SETTINGS_CAPTION = "设置"

# The command id of "设置…" in the tray menu.
MENU_SETTINGS = 1003

# The logical size of the settings window and the centre of the region-hotkey
# field inside it. GPUI lays the window out in logical pixels; the actual
# client area is scaled by the monitor DPI.
SETTINGS_LOGICAL_WIDTH = 620.0
REGION_HOTKEY_CENTER = (299.0, 146.0)

REG_KEY = r"Software\SnapAll"

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)


def be_dpi_aware():
    """The probe has to see the same pixels as the app."""
    try:
        user32.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]
        user32.SetProcessDpiAwarenessContext.restype = wt.BOOL
        user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    except Exception:
        pass


be_dpi_aware()

user32.PostMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
user32.PostMessageW.restype = wt.BOOL
user32.GetClassNameW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetClassNameW.restype = ctypes.c_int
user32.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.restype = ctypes.c_int
user32.EnumWindows.argtypes = [ctypes.c_void_p, wt.LPARAM]
user32.EnumWindows.restype = wt.BOOL
user32.IsWindowVisible.argtypes = [wt.HWND]
user32.IsWindowVisible.restype = wt.BOOL
user32.GetClientRect.argtypes = [wt.HWND, ctypes.POINTER(wt.RECT)]
user32.GetClientRect.restype = wt.BOOL
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetWindowThreadProcessId.restype = wt.DWORD
user32.SetForegroundWindow.argtypes = [wt.HWND]
user32.SetForegroundWindow.restype = wt.BOOL
user32.BringWindowToTop.argtypes = [wt.HWND]
user32.BringWindowToTop.restype = wt.BOOL
user32.AttachThreadInput.argtypes = [wt.DWORD, wt.DWORD, wt.BOOL]
user32.AttachThreadInput.restype = wt.BOOL
user32.keybd_event.argtypes = [ctypes.c_ubyte, ctypes.c_ubyte, wt.DWORD, ctypes.c_size_t]
user32.keybd_event.restype = None
kernel32.GetCurrentThreadId.restype = wt.DWORD

WM_KEYDOWN = 0x0100
WM_KEYUP = 0x0101
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
WM_COMMAND = 0x0111
VK_CONTROL = 0x11
VK_RETURN = 0x0D
VK_ESCAPE = 0x1B
VK_F9 = 0x78
MOD_CONTROL = 0x0002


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


def title_of(hwnd):
    buffer = ctypes.create_unicode_buffer(512)
    user32.GetWindowTextW(hwnd, buffer, 512)
    return buffer.value


def windows_of_class(cls):
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def callback(hwnd, _param):
        if class_of(hwnd) == cls:
            found.append(hwnd)
        return True

    user32.EnumWindows(callback, 0)
    return found


def pid_of(hwnd):
    owner = wt.DWORD()
    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
    return owner.value


def wait_for_settings(seconds, pid):
    """Wait for the GPUI settings window of the app."""
    deadline = time.time() + seconds
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def callback(hwnd, _param):
        if not user32.IsWindowVisible(hwnd):
            return True
        if title_of(hwnd) != SETTINGS_CAPTION:
            return True
        if pid is not None and pid_of(hwnd) != pid:
            return True
        found.append(hwnd)
        return False

    while time.time() < deadline:
        found.clear()
        user32.EnumWindows(callback, 0)
        if found:
            return found[0]
        time.sleep(0.2)
    return None


def click_logical(hwnd, point):
    """Click a point given in the window's logical layout coordinates."""
    client = wt.RECT()
    user32.GetClientRect(hwnd, ctypes.byref(client))
    width = client.right - client.left
    scale = width / SETTINGS_LOGICAL_WIDTH
    x = int(point[0] * scale)
    y = int(point[1] * scale)
    lparam = ((y & 0xFFFF) << 16) | (x & 0xFFFF)
    user32.PostMessageW(hwnd, WM_LBUTTONDOWN, 1, lparam)
    time.sleep(0.05)
    user32.PostMessageW(hwnd, WM_LBUTTONUP, 0, lparam)
    time.sleep(0.4)


def post_key(hwnd, vk):
    user32.PostMessageW(hwnd, WM_KEYDOWN, vk, 0)
    time.sleep(0.08)
    user32.PostMessageW(hwnd, WM_KEYUP, vk, 0)


def force_foreground(hwnd):
    """Bring the window to the front, even from another process."""
    user32.GetForegroundWindow.restype = wt.HWND
    script_thread = kernel32.GetCurrentThreadId()
    foreground = user32.GetForegroundWindow()
    foreground_thread = user32.GetWindowThreadProcessId(foreground, None)

    user32.AttachThreadInput(script_thread, foreground_thread, True)
    try:
        user32.BringWindowToTop(hwnd)
        user32.SetForegroundWindow(hwnd)
    finally:
        user32.AttachThreadInput(script_thread, foreground_thread, False)
    time.sleep(0.3)


def press_ctrl_f9():
    user32.keybd_event(VK_CONTROL, 0, 0, 0)
    user32.keybd_event(VK_F9, 0, 0, 0)
    time.sleep(0.05)
    user32.keybd_event(VK_F9, 0, 2, 0)
    user32.keybd_event(VK_CONTROL, 0, 2, 0)
    time.sleep(0.4)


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


def read_string_setting(name, default=None):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, REG_KEY) as key:
            value, _ = winreg.QueryValueEx(key, name)
            return value
    except OSError:
        return default


def write_string_setting(name, value):
    with winreg.CreateKeyEx(
        winreg.HKEY_CURRENT_USER, REG_KEY, 0, winreg.KEY_SET_VALUE
    ) as key:
        winreg.SetValueEx(key, name, 0, winreg.REG_SZ, value)


def run_e2e(args):
    exe = os.path.abspath(args.exe)
    if not os.path.exists(exe):
        log("FAIL the-exe-exists path=%s" % exe)
        return 1

    # The app relaunches itself elevated by default; the test drives it
    # without the UAC prompt.
    elevate = read_setting("Elevate", 1)
    write_setting("Elevate", 0)

    # The values of the user are put back at the end.
    saved = {
        "RegionVk": read_setting("RegionVk"),
        "RegionMods": read_setting("RegionMods"),
        "JpegQuality": read_setting("JpegQuality"),
        "MarkColor": read_setting("MarkColor"),
        "SaveRoot": read_string_setting("SaveRoot"),
    }

    exe_name = os.path.basename(exe)
    subprocess.run(["taskkill", "/IM", exe_name, "/F"], capture_output=True)
    time.sleep(0.5)

    process = subprocess.Popen([exe], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    ok = True
    try:
        agent = None
        deadline = time.time() + 20
        while time.time() < deadline:
            for window in windows_of_class(AGENT_CLASS):
                if pid_of(window) == process.pid:
                    agent = window
                    break
            if agent is not None:
                break
            time.sleep(0.2)
        if agent is None:
            log("FAIL the-tray-window-appears")
            return 1
        log("PASS the-tray-window-appears")

        # The settings window opens from the tray menu.
        user32.PostMessageW(agent, WM_COMMAND, MENU_SETTINGS, 0)
        settings = wait_for_settings(15, process.pid)
        if settings is None:
            log("FAIL the-settings-window-opens")
            return 1
        log("PASS the-settings-window-opens")

        # The hotkey recording really records: click the region-hotkey field,
        # then press Ctrl+F9 for real so that the modifier state is visible.
        force_foreground(settings)
        click_logical(settings, REGION_HOTKEY_CENTER)
        press_ctrl_f9()

        # Confirming with Enter writes the settings and closes the window.
        post_key(settings, VK_RETURN)
        time.sleep(1.0)
        ok &= check_true(
            "the-settings-window-closes-on-enter",
            wait_for_settings(2, process.pid) is None,
        )
        ok &= check("the-region-hotkey-is-written", 0x78, read_setting("RegionVk"))
        ok &= check("the-region-modifiers-are-written", MOD_CONTROL, read_setting("RegionMods"))
        ok &= check_true("the-app-is-still-alive", process.poll() is None)

        # Cancelling changes nothing: the values are put back, the window is
        # opened again and closed with Esc.
        for name, value in (
            ("RegionVk", saved["RegionVk"]),
            ("RegionMods", saved["RegionMods"]),
        ):
            if value is not None:
                write_setting(name, value)

        user32.PostMessageW(agent, WM_COMMAND, MENU_SETTINGS, 0)
        settings = wait_for_settings(15, process.pid)
        if settings is None:
            log("FAIL the-settings-window-opens-again")
            ok = False
        else:
            force_foreground(settings)
            post_key(settings, VK_ESCAPE)
            time.sleep(0.8)
            ok &= check_true(
                "the-settings-window-closes-on-escape",
                wait_for_settings(2, process.pid) is None,
            )
            ok &= check(
                "cancelling-changes-nothing",
                saved["RegionVk"],
                read_setting("RegionVk"),
            )
            ok &= check_true("the-app-is-still-alive-after-cancel", process.poll() is None)
    finally:
        try:
            process.terminate()
            process.wait(timeout=5)
        except Exception:
            subprocess.run(["taskkill", "/IM", exe_name, "/F"], capture_output=True)

        write_setting("Elevate", elevate)
        for name, value in (
            ("RegionVk", saved["RegionVk"]),
            ("RegionMods", saved["RegionMods"]),
            ("JpegQuality", saved["JpegQuality"]),
            ("MarkColor", saved["MarkColor"]),
        ):
            if value is not None:
                write_setting(name, value)
        if saved["SaveRoot"] is not None:
            write_string_setting("SaveRoot", saved["SaveRoot"])

    return 0 if ok else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", default=os.path.join("target", "release", "snapall_v2.exe"))
    args = parser.parse_args()

    code = run_e2e(args)
    log("E2E_SETTINGS RESULT failed=%d" % (0 if code == 0 else 1))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
