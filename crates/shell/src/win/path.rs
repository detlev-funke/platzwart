//! Path and UTF-16 helpers for Win32 / shell APIs.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

const BACKSLASH: u16 = b'\\' as u16;
const SLASH: u16 = b'/' as u16;
const COLON: u16 = b':' as u16;

pub(super) fn invalid_input(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// NUL-terminated UTF-16 for a Win32 call; `None` if `s` contains NUL.
pub(super) fn wide_nul(s: &OsStr) -> Option<Vec<u16>> {
    let mut wide: Vec<u16> = s.encode_wide().collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    Some(wide)
}

/// `path` as an absolute UTF-16 path in the form the shell understands
/// (no terminator): relative paths are resolved against the current
/// directory, `\\?\C:\…` becomes `C:\…`, `\\?\UNC\server\share` becomes
/// `\\server\share`, and trailing separators are removed (except for roots
/// like `C:\`).
pub(super) fn shell_path(path: &Path) -> io::Result<Vec<u16>> {
    let absolute = std::path::absolute(path)?;
    let mut wide: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(invalid_input("path contains a NUL character"));
    }
    strip_verbatim_prefix(&mut wide);
    trim_trailing_separators(&mut wide);
    Ok(wide)
}

/// A double-NUL-terminated list of [`shell_path`]s, as `SHFileOperationW`
/// wants it. Rejects `*` and `?`, which the shell would expand as wildcards.
pub(super) fn double_nul_list<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
) -> io::Result<Vec<u16>> {
    let mut list = Vec::new();
    for path in paths {
        let wide = shell_path(path)?;
        if wide
            .iter()
            .any(|&c| c == u16::from(b'*') || c == u16::from(b'?'))
        {
            return Err(invalid_input(
                "path contains wildcard characters or an unsupported \\\\?\\ prefix",
            ));
        }
        list.extend_from_slice(&wide);
        list.push(0);
    }
    if list.is_empty() {
        list.push(0);
    }
    list.push(0);
    Ok(list)
}

fn starts_with_ignore_ascii_case(wide: &[u16], prefix: &str) -> bool {
    let lower = |c: u16| {
        if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) {
            c + 32
        } else {
            c
        }
    };
    let prefix: Vec<u16> = prefix.encode_utf16().collect();
    wide.len() >= prefix.len()
        && wide
            .iter()
            .zip(&prefix)
            .all(|(&a, &b)| lower(a) == lower(b))
}

fn strip_verbatim_prefix(wide: &mut Vec<u16>) {
    if starts_with_ignore_ascii_case(wide, r"\\?\UNC\") {
        // `\\?\UNC\server\share` -> `\\server\share`
        wide.drain(2..8);
    } else if starts_with_ignore_ascii_case(wide, r"\\?\")
        && wide.get(5) == Some(&COLON)
        && wide
            .get(4)
            .is_some_and(|&c| c < 0x80 && (c as u8).is_ascii_alphabetic())
    {
        // `\\?\C:\…` -> `C:\…`
        wide.drain(..4);
    }
}

fn trim_trailing_separators(wide: &mut Vec<u16>) {
    let is_separator = |c: u16| c == BACKSLASH || c == SLASH;
    while wide.len() > 1 && wide.last().is_some_and(|&c| is_separator(c)) {
        let before = wide[wide.len() - 2];
        if before == COLON || is_separator(before) {
            break; // keep `C:\` and `\\`
        }
        wide.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(path: &str) -> String {
        String::from_utf16(&shell_path(Path::new(path)).unwrap()).unwrap()
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(shell(r"C:\"), r"C:\");
        assert_eq!(shell(r"C:\Windows\"), r"C:\Windows");
        assert_eq!(
            shell(r"C:\Windows\System32\..\explorer.exe"),
            r"C:\Windows\explorer.exe"
        );
        assert_eq!(shell(r"\\?\C:\Windows"), r"C:\Windows");
        assert_eq!(shell(r"\\?\UNC\server\share\dir"), r"\\server\share\dir");
        assert!(shell("relative.txt").ends_with(r"\relative.txt"));
        assert!(shell_path(Path::new("")).is_err());
    }

    #[test]
    fn double_nul_list_layout() {
        let list = double_nul_list([Path::new(r"C:\a"), Path::new(r"C:\b\")]).unwrap();
        let expected: Vec<u16> = "C:\\a\0C:\\b\0\0".encode_utf16().collect();
        assert_eq!(list, expected);
        assert!(double_nul_list([Path::new(r"C:\*.txt")]).is_err());
    }
}
