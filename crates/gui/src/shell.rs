//! Desktop integration: open, open with, reveal, properties, recycle bin.

use std::io;
use std::path::{Path, PathBuf};

use gpui_kit::App;

/// Whether the platform offers an "Open with" chooser and a properties dialog.
pub const HAS_OPEN_WITH: bool = cfg!(windows);
pub const HAS_PROPERTIES: bool = cfg!(windows);

pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") { tr!("Show in Finder") } else { tr!("Show in Explorer") }
}

/// Open with the program the desktop associates with the file.
pub fn open(path: &Path, cx: &App) {
    cx.open_with_system(path);
}

/// Show the entry selected in Explorer or Finder.
pub fn reveal(path: &Path, cx: &App) {
    cx.reveal_path(path);
}

/// Move to the recycle bin (Windows) or the trash (macOS).
pub fn trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| e.to_string())
}

/// Rename within the same folder; returns the new path.
pub fn rename(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    let new_name = new_name.trim();
    if new_name.is_empty() || new_name.contains(['/', '\\']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, tr!("Invalid name")));
    }
    let target = path.with_file_name(new_name);
    if target.exists() && !same_file_name_ignoring_case(path, &target) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, tr!("Name already exists")));
    }
    std::fs::rename(path, &target)?;
    Ok(target)
}

/// Renaming `a.txt` to `A.txt` is fine on case-insensitive file systems.
fn same_file_name_ignoring_case(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

#[cfg(windows)]
mod windows {
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;

    use windows_sys::Win32::UI::Shell::{SHOP_FILEPATH, SHObjectProperties, ShellExecuteW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain([0]).collect()
    }

    pub fn open_with(path: &Path) {
        let (verb, file) = (wide("openas"), wide(path));
        // SAFETY: NUL-terminated UTF-16 strings that outlive the call; null
        // window, parameters and directory are allowed.
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn properties(path: &Path) {
        let file = wide(path);
        // SAFETY: NUL-terminated UTF-16 path that outlives the call. The shell
        // shows the dialog on its own thread.
        unsafe {
            SHObjectProperties(std::ptr::null_mut(), SHOP_FILEPATH as u32, file.as_ptr(), std::ptr::null());
        }
    }
}

/// The "Open with" chooser. Does nothing where unsupported.
pub fn open_with(path: &Path) {
    #[cfg(windows)]
    windows::open_with(path);
    #[cfg(not(windows))]
    let _ = path;
}

/// The file's properties dialog. Does nothing where unsupported.
pub fn properties(path: &Path) {
    #[cfg(windows)]
    windows::properties(path);
    #[cfg(not(windows))]
    let _ = path;
}
