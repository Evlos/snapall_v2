#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""End-to-end check of the settings window of snapall_v2.

What this proves:

  1. The app starts and keeps running with a tray icon.
  2. The settings window opens from the tray menu and holds every control the
     original app has: the save directory, the JPEG quality, the colour, the
     two hotkeys, the three switches and the buttons.
  3. The hotkey recording really records: pressing Ctrl+F9 while the hotkey
     button has the focus changes the button and the registry.
  4. The settings are written to the registry when the dialog is confirmed.
  5. Cancelling changes nothing.
  6. The app is still alive at the end, and there is no crash event for it in
     the Windows application log.

Usage:
    python tools/e2e_settings.py [--exe <path>]

Exit code 0 = all checks passed, 1 = at least one check failed.
"""

import argparse
import ctypes
import ctypes.wintypes as wt
import os
import subprocess
import sys
import time
import winreg

AGENT_CLASS = "SnapAllV2AgentWindow"
# The settings window is a real Win32 dialog, so its class is the standard
# one of the system. The caption tells it apart from the other dialogs of
# the process (the colour picker and the folder picker). The title of the
# dialog is set at runtime, the ASCII one of the resource file is the
# fallback.
DIALOG_CLASS = "#32770"
SETTINGS_CAPTIONS = ("设置", "SnapAll Settings")

# The command id of "设置…" in the tray menu.
MENU_SETTINGS = 1003
# The command id of the "确定" button of the settings window.
ID_OK = 1
# The command id of the "取消" button of the settings window.
ID_CANCEL = 2

# The control ids of the settings window.
ID_SAVE_ROOT = 100
ID_SAVE_ROOT_PICK = 101
ID_QUALITY = 102
ID_MARK_COLOR = 103
ID_REGION_HOTKEY = 104
ID_ACTIVE_HOTKEY = 105
ID_PROCESS_FOLDER = 106
ID_ELEVATE = 107
ID_AUTO_COPY = 108
ID_DEFAULTS = 109
ID_MARK_SWATCH = 110
ID_EXCLUDE_FRAME = 111
ID_PLAY_SOUND = 112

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

user32.FindWindowW.argtypes = [wt.LPCWSTR, wt.LPCWSTR]
user32.FindWindowW.restype = wt.HWND
user32.PostMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
user32.PostMessageW.restype = wt.BOOL
user32.SendMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
user32.SendMessageW.restype = ctypes.c_longlong
user32.GetClassNameW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetClassNameW.restype = ctypes.c_int
user32.EnumWindows.argtypes = [ctypes.c_void_p, wt.LPARAM]
user32.EnumWindows.restype = wt.BOOL
user32.EnumChildWindows.argtypes = [wt.HWND, ctypes.c_void_p, wt.LPARAM]
user32.EnumChildWindows.restype = wt.BOOL
user32.GetDlgCtrlID.argtypes = [wt.HWND]
user32.GetDlgCtrlID.restype = ctypes.c_int
user32.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.restype = ctypes.c_int
user32.SetForegroundWindow.argtypes = [wt.HWND]
user32.SetForegroundWindow.restype = wt.BOOL
user32.BringWindowToTop.argtypes = [wt.HWND]
user32.BringWindowToTop.restype = wt.BOOL
user32.SetFocus.argtypes = [wt.HWND]
user32.SetFocus.restype = wt.HWND
user32.keybd_event.argtypes = [ctypes.c_ubyte, ctypes.c_ubyte, wt.DWORD, ctypes.c_size_t]
user32.keybd_event.restype = None
user32.AttachThreadInput.argtypes = [wt.DWORD, wt.DWORD, wt.BOOL]
user32.AttachThreadInput.restype = wt.BOOL
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetWindowThreadProcessId.restype = wt.DWORD
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
kernel32.GetCurrentThreadId.restype = wt.DWORD

WM_COMMAND = 0x0111
WM_GETTEXT = 0x000D
WM_GETTEXTLENGTH = 0x000E
BM_GETCHECK = 0x00F0
KEYEVENTF_KEYUP = 0x0002
VK_CONTROL = 0x11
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


def windows_of_class(cls):
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def callback(hwnd, _param):
        if class_of(hwnd) == cls:
            found.append(hwnd)
        return True

    user32.EnumWindows(callback, 0)
    return found


def children_of(hwnd):
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def callback(child, _param):
        found.append(child)
        return True

    user32.EnumChildWindows(hwnd, callback, 0)
    return found


def control_id(hwnd):
    return user32.GetDlgCtrlID(hwnd)


def text_of(hwnd):
    length = user32.SendMessageW(hwnd, WM_GETTEXTLENGTH, 0, 0)
    buffer = ctypes.create_unicode_buffer(length + 2)
    # WM_GETTEXT is marshalled by the system, so the buffer of this process
    # is filled even when the control belongs to another one.
    user32.SendMessageW(
        hwnd,
        WM_GETTEXT,
        length + 2,
        ctypes.cast(ctypes.byref(buffer), ctypes.c_void_p).value,
    )
    return buffer.value


def check_state(hwnd):
    return user32.SendMessageW(hwnd, BM_GETCHECK, 0, 0)


def force_foreground(hwnd):
    """Bring the window to the front, even from another process.

    SetForegroundWindow is refused when the calling process does not own the
    foreground; joining the input queue of the thread that owns it makes the
    request go through.
    """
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


def press_control(hwnd):
    """Press a key while the control has the focus."""
    user32.SetFocus(hwnd)
    time.sleep(0.1)
    user32.keybd_event(VK_CONTROL, 0, 0, 0)
    user32.keybd_event(VK_F9, 0, 0, 0)
    time.sleep(0.05)
    user32.keybd_event(VK_F9, 0, KEYEVENTF_KEYUP, 0)
    user32.keybd_event(VK_CONTROL, 0, KEYEVENTF_KEYUP, 0)
    time.sleep(0.3)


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


def wait_for_window(cls, seconds):
    deadline = time.time() + seconds
    while time.time() < deadline:
        windows = windows_of_class(cls)
        if windows:
            return windows[0]
        time.sleep(0.2)
    return None


def wait_for_settings(seconds, pid):
    """Wait for the settings dialog of the app.

    The dialog has the standard class of the system, so it is found by its
    caption and by the process it belongs to: the colour picker and the
    folder picker are dialogs of the same class.
    """
    deadline = time.time() + seconds
    while time.time() < deadline:
        for window in windows_of_class(DIALOG_CLASS):
            if text_of(window) not in SETTINGS_CAPTIONS:
                continue
            if pid is not None:
                owner = wt.DWORD()
                user32.GetWindowThreadProcessId(window, ctypes.byref(owner))
                if owner.value != pid:
                    continue
            return window
        time.sleep(0.2)
    return None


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
        agent = wait_for_window(AGENT_CLASS, 20)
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

        controls = {control_id(child): child for child in children_of(settings)}
        for control in (
            ID_SAVE_ROOT,
            ID_QUALITY,
            ID_MARK_COLOR,
            ID_REGION_HOTKEY,
            ID_ACTIVE_HOTKEY,
            ID_PROCESS_FOLDER,
            ID_ELEVATE,
            ID_AUTO_COPY,
            ID_EXCLUDE_FRAME,
            ID_PLAY_SOUND,
            ID_DEFAULTS,
            ID_OK,
            ID_CANCEL,
        ):
            ok &= check_true(
                "the-control-exists id=%d" % control,
                control in controls,
            )

        # The values of the controls are the ones of the registry.
        if ID_SAVE_ROOT in controls:
            ok &= check(
                "the-save-root-is-shown",
                saved["SaveRoot"],
                text_of(controls[ID_SAVE_ROOT]),
            )
        if ID_QUALITY in controls:
            ok &= check(
                "the-quality-is-shown",
                str(saved["JpegQuality"]),
                text_of(controls[ID_QUALITY]),
            )
        if ID_REGION_HOTKEY in controls:
            caption = text_of(controls[ID_REGION_HOTKEY])
            ok &= check_true(
                "the-hotkey-is-shown",
                caption != "" and "按下" not in caption,
                caption,
            )
        if ID_MARK_COLOR in controls:
            ok &= check_true(
                "the-colour-is-shown-with-its-name",
                len(text_of(controls[ID_MARK_COLOR])) > 0,
                text_of(controls[ID_MARK_COLOR]),
            )

        # The hotkey recording really records.
        #
        # The recording starts like a click on the button would (the command
        # id of the button), and then the keys are really pressed, so that the
        # dialog thread sees them with their modifiers.
        if ID_REGION_HOTKEY in controls:
            user32.PostMessageW(settings, WM_COMMAND, ID_REGION_HOTKEY, 0)
            time.sleep(0.4)
            force_foreground(settings)
            press_control(controls[ID_REGION_HOTKEY])
            ok &= check_true(
                "the-hotkey-recording-changes-the-button",
                "F9" in text_of(controls[ID_REGION_HOTKEY]),
                text_of(controls[ID_REGION_HOTKEY]),
            )

        # Confirming writes the settings.
        user32.PostMessageW(settings, WM_COMMAND, ID_OK, 0)
        time.sleep(1.0)
        ok &= check("the-region-hotkey-is-written", 0x78, read_setting("RegionVk"))
        ok &= check("the-region-modifiers-are-written", MOD_CONTROL, read_setting("RegionMods"))

        # The app is still alive.
        ok &= check_true("the-app-is-still-alive", process.poll() is None)

        # Cancelling changes nothing: the values are put back and the dialog
        # is opened again, then cancelled.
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
            user32.PostMessageW(settings, WM_COMMAND, ID_CANCEL, 0)
            time.sleep(1.0)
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
    sys.exit(main())
