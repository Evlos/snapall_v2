//! Saving screenshots to disk.

use crate::image::BgraImage;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Writes the image as a JPEG into `dir`, using a unique file name derived
/// from `base`, and returns the path written.
pub fn save_jpeg(dir: &Path, base: &str, image: &BgraImage, quality: u8) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create save directory {}", dir.display()))?;

    let path = unique_path(dir, base, "jpg");
    let bytes = image
        .encode_jpeg(quality)
        .with_context(|| format!("failed to encode {}", path.display()))?;

    std::fs::write(&path, &bytes)
        .with_context(|| format!("failed to write {}", path.display()))?;

    Ok(path)
}

/// Returns a path inside `dir` that does not exist yet.
///
/// The base name gets a `_1`, `_2`, ... suffix until an unused name is found;
/// after 9999 attempts `_x` is used as the suffix.
pub fn unique_path(dir: &Path, base: &str, ext: &str) -> PathBuf {
    // The original passes the extension with its dot (`L".jpg"`).
    let ext = if ext.starts_with('.') {
        ext.to_string()
    } else {
        format!(".{ext}")
    };

    let candidate = dir.join(format!("{base}{ext}"));
    if !candidate.exists() {
        return candidate;
    }

    for i in 1..10_000 {
        let candidate = dir.join(format!("{base}_{i}{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }

    dir.join(format!("{base}_x{ext}"))
}

/// Builds the directory a capture is saved into.
///
/// The process folder is only appended when it is enabled and the process name
/// is known.
pub fn save_dir_for(root: &str, process_name: &str, use_process_folder: bool) -> PathBuf {
    let trimmed = root.trim_end_matches(['\\', '/']);
    if use_process_folder && !process_name.is_empty() && process_name != "unknown" {
        PathBuf::from(format!("{}\\{}", trimmed, process_name))
    } else {
        PathBuf::from(trimmed)
    }
}

/// A file name derived from the current local time.
pub fn timestamp_name() -> String {
    // `Win32_System_SystemInformation` is enabled through feature unification
    // with `gpui_platform_windows`, which depends on the same `windows` crate
    // version.
    use windows::Win32::System::SystemInformation::GetLocalTime;

    // SAFETY: `GetLocalTime` only writes into the returned value.
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}
