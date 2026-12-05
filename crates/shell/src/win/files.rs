//! Renaming that never replaces what is there.

use std::io;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

use super::path::{invalid_input, wide_nul};

pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let from = wide_nul(from.as_os_str()).ok_or_else(|| invalid_input("path contains a NUL character"))?;
    let to = wide_nul(to.as_os_str()).ok_or_else(|| invalid_input("path contains a NUL character"))?;
    // No MOVEFILE_REPLACE_EXISTING: a name taken fails with
    // ERROR_ALREADY_EXISTS / ERROR_FILE_EXISTS (`AlreadyExists`), in one
    // step – nothing can come between a check and the rename. Another case
    // of the same name is the same entry, and goes.
    // SAFETY: both NUL-terminated UTF-16, alive for the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::rename_no_replace;

    /// A free name is taken; a taken one is refused and both stay as they
    /// were; another case of the same name is fine.
    #[test]
    fn never_replaces() {
        let dir = std::env::temp_dir().join(format!("platzwart-no-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        let err = rename_no_replace(&dir.join("a.txt"), &dir.join("b.txt")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "a");
        rename_no_replace(&dir.join("a.txt"), &dir.join("c.txt")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("c.txt")).unwrap(), "a");
        rename_no_replace(&dir.join("c.txt"), &dir.join("C.TXT")).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.contains(&"C.TXT".to_string()), "{names:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
