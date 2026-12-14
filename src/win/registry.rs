//! Persistent settings, stored under `HKCU\Software\SnapAll`.
//!
//! The value names match the original C++ app exactly so that an existing
//! installation keeps its customisations.

use anyhow::{anyhow, Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAP_VIRTUAL_KEY_TYPE};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ, REG_VALUE_TYPE,
};

pub const REG_SUBKEY: &str = r"Software\SnapAll";

pub const DEFAULT_SAVE_ROOT: &str = r"E:\Screenshots\snapall";
pub const DEFAULT_MARK_COLOR: u32 = 0x0000_00FF; // COLORREF red
pub const DEFAULT_JPEG_QUALITY: u8 = 85;

/// Hotkey modifiers, mirroring the Win32 `MOD_*` values.
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;

pub const VK_SNAPSHOT: u32 = 0x2C;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Root directory screenshots are written to.
    pub save_root: String,
    /// Colour used for annotations, as a Win32 `COLORREF` (0x00BBGGRR).
    pub mark_color: u32,
    /// JPEG quality, 1-100.
    pub jpeg_quality: u8,
    /// Modifiers for the region-capture hotkey.
    pub region_mods: u32,
    /// Virtual key for the region-capture hotkey.
    pub region_vk: u32,
    /// Modifiers for the active-window-capture hotkey.
    pub active_mods: u32,
    /// Virtual key for the active-window-capture hotkey.
    pub active_vk: u32,
    /// Whether screenshots are filed under a subfolder named after the
    /// foreground process.
    pub use_process_folder: bool,
    /// Whether the app relaunches itself elevated on startup.
    pub elevate: bool,
    /// Whether saving a screenshot also copies it to the clipboard.
    pub auto_copy_on_save: bool,
    /// Whether the capture of a window leaves out its title bar and frame.
    pub exclude_frame: bool,
    /// Whether a sound is played after a screenshot.
    pub play_sound: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            save_root: DEFAULT_SAVE_ROOT.to_string(),
            mark_color: DEFAULT_MARK_COLOR,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            region_mods: MOD_ALT | MOD_SHIFT,
            region_vk: u32::from(b'F'),
            active_mods: 0,
            active_vk: VK_SNAPSHOT,
            use_process_folder: true,
            elevate: true,
            auto_copy_on_save: true,
            exclude_frame: true,
            // The sound is off by default: a screenshot should be silent
            // unless the user asks for it.
            play_sound: false,
        }
    }
}

impl Settings {
    /// Reads the settings from the registry, falling back to the defaults for
    /// any value that is missing or invalid.
    pub fn load() -> Self {
        let mut settings = Settings::default();

        // A missing or unreadable value must leave the default alone: reading
        // "0" out of a failed lookup is what turned the mark colour black in
        // the original app.
        if let Some(value) = read_dword("MarkColor") {
            settings.mark_color = value;
        }
        if let Some(value) = read_dword("JpegQuality") {
            settings.jpeg_quality = value.clamp(1, 100) as u8;
        }
        if let Some(value) = read_dword("RegionMods") {
            settings.region_mods = value;
        }
        if let Some(value) = read_dword("RegionVk") {
            settings.region_vk = value;
        }
        // The value names stay `FullMods`/`FullVk`: the shortcut used to mean
        // "capture the whole screen", renaming it would drop the user's
        // customised combination.
        if let Some(value) = read_dword("FullMods") {
            settings.active_mods = value;
        }
        if let Some(value) = read_dword("FullVk") {
            settings.active_vk = value;
        }
        if let Some(value) = read_dword("UseProcessFolder") {
            settings.use_process_folder = value != 0;
        }
        if let Some(value) = read_dword("Elevate") {
            settings.elevate = value != 0;
        }
        if let Some(value) = read_dword("AutoCopyOnSave") {
            settings.auto_copy_on_save = value != 0;
        }
        if let Some(value) = read_dword("ExcludeFrame") {
            settings.exclude_frame = value != 0;
        }
        if let Some(value) = read_dword("PlaySound") {
            settings.play_sound = value != 0;
        }
        if let Some(value) = read_string("SaveRoot") {
            if !value.is_empty() {
                settings.save_root = value;
            }
        }

        settings
    }

    /// Writes the settings back to the registry.
    pub fn save(&self) -> Result<()> {
        write_dword("MarkColor", self.mark_color)?;
        write_dword(
            "JpegQuality",
            u32::from(self.jpeg_quality.clamp(1, 100)),
        )?;
        write_dword("RegionMods", self.region_mods)?;
        write_dword("RegionVk", self.region_vk)?;
        write_dword("FullMods", self.active_mods)?;
        write_dword("FullVk", self.active_vk)?;
        write_dword(
            "UseProcessFolder",
            u32::from(self.use_process_folder),
        )?;
        write_dword("Elevate", u32::from(self.elevate))?;
        write_dword("AutoCopyOnSave", u32::from(self.auto_copy_on_save))?;
        write_dword("ExcludeFrame", u32::from(self.exclude_frame))?;
        write_dword("PlaySound", u32::from(self.play_sound))?;
        write_string("SaveRoot", &self.save_root)?;
        Ok(())
    }
}

/// A NUL-terminated UTF-16 copy of `text`.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Formats a hotkey for display, for example "Alt+Shift+F".
///
/// The name of the key comes from a built-in table, because
/// `GetKeyNameTextW` returns 0 for every key on some systems.
pub fn format_hotkey((mods, key): (u32, u32)) -> String {
    if key == 0 {
        return "未设置".to_string();
    }

    let mut parts = Vec::new();
    if mods & MOD_CONTROL != 0 {
        parts.push("Ctrl");
    }
    if mods & MOD_ALT != 0 {
        parts.push("Alt");
    }
    if mods & MOD_SHIFT != 0 {
        parts.push("Shift");
    }
    if mods & MOD_WIN != 0 {
        parts.push("Win");
    }

    let name = key_name(key);
    if !name.is_empty() {
        parts.push(&name);
    }
    parts.join("+")
}

/// The name of a virtual key, for the hotkey display.
pub fn key_name(key: u32) -> String {
    if (0x41..=0x5A).contains(&key) {
        return ((key as u8) as char).to_string();
    }
    match key {
        0x2C => "PrintScreen".into(),
        0x70..=0x7B => format!("F{}", key - 0x6F),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x1B => "Esc".into(),
        0x09 => "Tab".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        _ => {
            // Anything else is shown as its translated character, which at
            // least tells the user roughly which key it is.
            // SAFETY: MapVirtualKeyW only translates a key code.
            let name = unsafe { MapVirtualKeyW(key, MAP_VIRTUAL_KEY_TYPE(0)) };
            if name == 0 {
                String::new()
            } else {
                (name as u8 as char).to_string()
            }
        }
    }
}

/// The name of a colour, in Chinese.
///
/// A light colour is hard to see on a light background, so the name is always
/// shown next to the colour.
pub fn color_name(colorref: u32) -> String {
    let r = colorref & 0xFF;
    let g = (colorref >> 8) & 0xFF;
    let b = (colorref >> 16) & 0xFF;

    match (r, g, b) {
        (255, 0, 0) => "红色".to_string(),
        (255, 255, 255) => "白色".to_string(),
        (0, 0, 0) => "黑色".to_string(),
        (0, 0, 255) => "蓝色".to_string(),
        (0, 255, 0) => "绿色".to_string(),
        (255, 255, 0) => "黄色".to_string(),
        (255, 0, 255) => "品红".to_string(),
        (0, 255, 255) => "青色".to_string(),
        _ => format!("#{r:02X}{g:02X}{b:02X}"),
    }
}

/// Reads a `REG_DWORD` value. `None` means "not there" or "not readable".
fn read_dword(name: &str) -> Option<u32> {
    let subkey = wide(REG_SUBKEY);
    let value_name = wide(name);

    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // RegGetValueW wants the buffer size on input; the return code tells us
    // whether the value was really there.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    Some(data)
}

/// Reads a `REG_SZ` value. `None` means "not there" or "not readable".
fn read_string(name: &str) -> Option<String> {
    let subkey = wide(REG_SUBKEY);
    let value_name = wide(name);

    let mut size: u32 = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS || size == 0 {
        return None;
    }

    let mut buffer = vec![0u16; size as usize / 2 + 1];
    let mut written = size;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut std::ffi::c_void),
            Some(&mut written),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }

    let units = &buffer[..(written as usize / 2).min(buffer.len())];
    // The stored string is NUL terminated; drop the terminator.
    let units = units.split(|&unit| unit == 0).next().unwrap_or(units);
    String::from_utf16(units).ok()
}

/// Writes a value of an arbitrary type into the settings key.
fn write_value(name: &str, value_type: REG_VALUE_TYPE, data: &[u8]) -> Result<()> {
    let subkey = wide(REG_SUBKEY);
    let value_name = wide(name);

    let mut key = HKEY::default();
    // SAFETY: `key` is a valid out-parameter for the whole call.
    let mut status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        // SAFETY: same out-parameter contract as above.
        status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        };
    }
    if status != ERROR_SUCCESS {
        return Err(anyhow!(
            "could not open HKCU\\{REG_SUBKEY} for writing (code {})",
            status.0
        ));
    }

    // SAFETY: `key` is an open registry key and `data` outlives the call.
    let result = unsafe {
        RegSetValueExW(key, PCWSTR(value_name.as_ptr()), None, value_type, Some(data))
    };
    // SAFETY: closing the key we just opened.
    let _ = unsafe { RegCloseKey(key) };

    if result != ERROR_SUCCESS {
        return Err(anyhow!(
            "could not write the registry value {name} (code {})",
            result.0
        ));
    }
    Ok(())
}

/// Reads a raw dword value of the settings key.
///
/// The self test uses this to look at the values it wrote itself.
pub fn read_value(name: &str) -> Option<u32> {
    read_dword(name)
}

/// Writes a raw dword value into the settings key.
pub fn write_dword_value(name: &str, value: u32) -> Result<()> {
    write_dword(name, value)
}

/// Deletes a value of the settings key.
///
/// The self test uses this to pretend that the app runs for the first time.
pub fn delete_value(name: &str) -> Result<()> {
    let subkey = wide(REG_SUBKEY);
    let value_name = wide(name);

    let mut key = HKEY::default();
    // SAFETY: `key` is a valid out-parameter for the whole call.
    let mut status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut key,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(anyhow!(
            "could not open HKCU\\{REG_SUBKEY} (code {})",
            status.0
        ));
    }

    // SAFETY: the key is open and the value name is a valid buffer.
    status = unsafe { RegDeleteValueW(key, PCWSTR(value_name.as_ptr())) };
    // SAFETY: the key was opened by this function.
    let _ = unsafe { RegCloseKey(key) };

    if status != ERROR_SUCCESS {
        return Err(anyhow!(
            "could not delete the registry value {name} (code {})",
            status.0
        ));
    }
    Ok(())
}

/// Whether the hint for the first run has been shown already.
pub fn first_run_shown() -> bool {
    read_dword("FirstRunShown").is_some_and(|value| value != 0)
}

/// Remembers that the hint for the first run has been shown.
pub fn set_first_run_shown() {
    let _ = write_dword("FirstRunShown", 1);
}

fn write_dword(name: &str, value: u32) -> Result<()> {
    write_value(name, REG_DWORD, &value.to_le_bytes())
}

fn write_string(name: &str, value: &str) -> Result<()> {
    let units = wide(value);
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for unit in units {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    write_value(name, REG_SZ, &bytes).with_context(|| format!("could not write {name}"))
}
