//! Linux backend: what the freedesktop.org desktops offer – `xdg-open`, the
//! file manager over D-Bus (`org.freedesktop.FileManager1`), files on the
//! clipboard the way file managers put them there (`text/uri-list`,
//! `x-special/gnome-copied-files`) – and copy / move of its own
//! ([`crate::copy`]), icons from the icon theme, thumbnails from the
//! desktop's cache. What Linux has nothing for (Explorer's menu and
//! preview pane, the registry …) is [`crate::unsupported`]'s.

mod clipboard;
mod data_control;
mod desktop;
mod drag;
mod icons;
mod network;
mod thumbnailer;

use std::io;
use std::path::{Path, PathBuf};

use crate::{FileOp, OpOutcome, OpUi};

pub(crate) use crate::unsupported::{
    PreviewPane, ShellMenu, can_paste_from_clipboard, enable_backup_reading, is_elevated, paste_from_clipboard,
    program_name, registry, start_in_front, virtual_files_from_clipboard,
};
pub(crate) use clipboard::{
    clear_file_clipboard, clipboard_data, clipboard_formats, clipboard_sequence, copy_files_to_clipboard, files_from_clipboard,
};
pub(crate) use drag::drag_out;
pub(crate) use desktop::{Handle, has_open_with, has_properties, open, open_with_dialog, properties, reveal, wait};
pub(crate) use icons::{folder_icon, icon_for_extension, icon_for_path};
pub(crate) use network::{log_in, mount_share, network_entries, network_shares};

/// A picture of the file: the one the desktop's file manager cached
/// (videos, PDFs …), else for an image the image itself
/// ([`crate::thumbnails`]), else one made now by the desktop's
/// thumbnailers (see `thumbnailer.rs`, which can take seconds); else,
/// unless `only_thumbnail`, its icon at that size.
pub(crate) fn thumbnail(path: &Path, size: u32, only_thumbnail: bool) -> Option<crate::Icon> {
    let cache = crate::thumbnails::cache_dir();
    crate::thumbnails::thumbnail(cache.as_deref(), path, size)
        .or_else(|| thumbnailer::make(cache.as_deref()?, path, size))
        .or_else(|| (!only_thumbnail).then(|| icons::icon_at(path, size)).flatten())
}

/// The cache's file with a picture of the file for a preview: one large
/// enough, else made now (into the folder for `size`), else the largest
/// there is.
pub(crate) fn thumbnail_file(path: &Path, size: u32) -> Option<PathBuf> {
    let cache = crate::thumbnails::cache_dir()?;
    crate::thumbnails::cached_file(&cache, path, size, true).or_else(|| {
        let _ = thumbnailer::make(&cache, path, size);
        crate::thumbnails::cached_file(&cache, path, size, false)
    })
}

/// A picture of the file there is already – cached, or the image itself –
/// else its icon: never waits for one to be made.
pub(crate) fn picture_at_hand(path: &Path, size: u32) -> Option<crate::Icon> {
    crate::thumbnails::thumbnail(crate::thumbnails::cache_dir().as_deref(), path, size).or_else(|| icons::icon_at(path, size))
}

/// No asking for administrator rights here (the app offers it on Windows
/// only).
pub(crate) fn start_elevated(_program: &Path, _arguments: &std::ffi::OsStr, _owner: isize) -> io::Result<Option<Handle>> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "starting with administrator rights is not supported on Linux"))
}

/// No dialogs on Linux: a name taken gets a free one, as with
/// [`OpUi::Silent`], and nothing is ever replaced.
pub(crate) fn file_operation(op: FileOp, sources: &[PathBuf], dest_dir: &Path, _ui: OpUi, control: &crate::Control) -> io::Result<OpOutcome> {
    crate::copy::file_operation(op, sources, dest_dir, control)
}

pub(crate) fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)], _ui: OpUi, control: &crate::Control) -> io::Result<OpOutcome> {
    crate::copy::file_operation_each(op, pairs, control)
}

/// In one step where the file system can (`renameat2` with
/// `RENAME_NOREPLACE`), else checked, then renamed. Another case of the
/// same name, where the file system does not tell case apart (a FAT stick,
/// a folder with casefolding), is the same entry and goes.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let c = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL character"));
    let (from_c, to_c) = (c(from)?, c(to)?);
    // SAFETY: both NUL-terminated C strings, alive for the call; AT_FDCWD
    // resolves relative paths against the current directory.
    let result = unsafe { libc::renameat2(libc::AT_FDCWD, from_c.as_ptr(), libc::AT_FDCWD, to_c.as_ptr(), libc::RENAME_NOREPLACE) };
    if result == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EEXIST) if same_entry(from, to) => std::fs::rename(from, to),
        // The file system (or an old kernel) cannot do it in one step.
        Some(libc::EINVAL | libc::ENOSYS) => crate::unsupported::rename_no_replace(from, to),
        _ => Err(err),
    }
}

fn same_entry(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use crate::rename_no_replace;

    /// A free name is taken; a taken one is refused and both stay as they
    /// were.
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
        // Linux tells case apart: another case is another name.
        rename_no_replace(&dir.join("c.txt"), &dir.join("C.TXT")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("C.TXT")).unwrap(), "a");
        let err = rename_no_replace(&dir.join("gibt-es-nicht"), &dir.join("d.txt")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
