//! The app's settings files: one small text file per kind (`zoom.txt`,
//! `layout.txt` …) in [`config_dir`]. [`read`] and [`write`](fn@write) are the way
//! in and out – the modules keep only their file's name and its format.
//!
//! While tests run they read and write nothing: `cfg!(test)` for this
//! crate's tests, the feature `no-settings` for the app's (its
//! dev-dependency switches it on). So no test sees or changes the settings
//! of whoever runs it.

use std::io;
use std::path::PathBuf;

use crate::browse::config_dir;

/// Settings are neither read nor written.
const OFF: bool = cfg!(test) || cfg!(feature = "no-settings");

/// Where the settings file `name` lives; `None` without a settings folder,
/// and while tests run.
pub fn path(name: &str) -> Option<PathBuf> {
    if OFF {
        return None;
    }
    config_dir().map(|dir| dir.join(name))
}

/// The settings file `name`, if there is one.
pub fn read(name: &str) -> Option<String> {
    std::fs::read_to_string(path(name)?).ok()
}

/// Writes the settings file `name` whole: to `name.tmp` first, then over
/// the old one, so a crash in between leaves the old file, never half a new
/// one. The settings folder is made if missing. Nothing while tests run.
pub fn write(name: &str, text: &str) -> io::Result<()> {
    let Some(file) = path(name) else { return Ok(()) };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = file.with_file_name(format!("{name}.tmp"));
    std::fs::write(&new, text)?;
    std::fs::rename(&new, &file)
}

#[cfg(test)]
mod tests {
    /// In tests nothing is read or written – not even where a settings
    /// folder exists.
    #[test]
    fn off_while_testing() {
        assert_eq!(super::path("zoom.txt"), None);
        assert_eq!(super::read("zoom.txt"), None);
        assert!(super::write("zoom.txt", "2.0\n").is_ok());
    }
}
