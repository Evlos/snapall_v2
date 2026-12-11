//! Persistent settings, stored under `HKCU\Software\SnapAll`.
//!
//! The value names match the original C++ app exactly so that an existing
//! installation keeps its customisations.

use anyhow::Result;

pub const REG_SUBKEY: &str = r"Software\SnapAll";

pub const DEFAULT_SAVE_ROOT: &str = r"E:\Screenshots\snapall";
pub const DEFAULT_MARK_COLOR: u32 = 0x0000_00FF; // COLORREF red
pub const DEFAULT_JPEG_QUALITY: u8 = 85;

/// Hotkey modifiers, mirroring the Win32 `MOD_*` values.
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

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
        }
    }
}

impl Settings {
    /// Reads the settings from the registry, falling back to the defaults for
    /// any value that is missing or invalid.
    pub fn load() -> Self {
        todo!()
    }

    /// Writes the settings back to the registry.
    pub fn save(&self) -> Result<()> {
        todo!()
    }
}
