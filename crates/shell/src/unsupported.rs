//! Fallbacks for what a platform has no shell backend for: on macOS
//! everything but copy and move (for now; see `crate::macos`), on Linux
//! what its desktops have nothing like (see `crate::linux`). Both take the
//! rest from here.

// Linux and macOS use only some of it.
#![cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]

use std::io;
use std::path::{Path, PathBuf};

use crate::{ClipboardFiles, ClipboardFormat, FileOp, Icon, IconSize, MenuEntry, OpOutcome, OpUi, PreviewStatus};

pub(crate) struct PreviewPane;

impl PreviewPane {
    pub(crate) fn new(_parent: isize, _background: u32) -> Self {
        Self
    }

    pub(crate) fn has_handler(_path: &Path) -> bool {
        false
    }

    pub(crate) fn show(&self, _path: &Path) {}

    pub(crate) fn clear(&self) {}

    pub(crate) fn place(&self, _rect: (i32, i32, i32, i32), _visible: bool) {}

    pub(crate) fn status(&self) -> PreviewStatus {
        PreviewStatus::Failed
    }
}

pub(crate) struct ShellMenu;

impl ShellMenu {
    pub(crate) fn new(_paths: &[PathBuf], _window: isize) -> io::Result<Self> {
        Err(unsupported())
    }

    pub(crate) fn entries(&self) -> &[MenuEntry] {
        &[]
    }

    pub(crate) fn invoke(&self, _id: u32, _window: isize) -> io::Result<()> {
        Err(unsupported())
    }
}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "shell integration is not supported on this platform",
    )
}

pub(crate) fn icon_for_extension(_ext: &str, _size: IconSize) -> Option<Icon> {
    None
}

pub(crate) fn icon_for_path(_path: &Path, _size: IconSize) -> Option<Icon> {
    None
}

pub(crate) fn folder_icon(_size: IconSize, _open: bool) -> Option<Icon> {
    None
}

pub(crate) fn program_name(_path: &Path) -> Option<String> {
    None
}

pub(crate) fn thumbnail(_path: &Path, _size: u32, _only_thumbnail: bool) -> Option<Icon> {
    None
}

pub(crate) fn thumbnail_file(_path: &Path, _size: u32) -> Option<PathBuf> {
    None
}

pub(crate) fn copy_files_to_clipboard(_paths: &[PathBuf], _cut: bool) -> io::Result<()> {
    Err(unsupported())
}

pub(crate) fn files_from_clipboard() -> Option<ClipboardFiles> {
    None
}

pub(crate) fn clipboard_sequence() -> u32 {
    0
}

pub(crate) fn clipboard_formats() -> io::Result<Vec<ClipboardFormat>> {
    Err(unsupported())
}

pub(crate) fn clipboard_data(_format: u32, _limit: usize) -> io::Result<Vec<u8>> {
    Err(unsupported())
}

pub(crate) fn clear_file_clipboard() -> io::Result<bool> {
    Err(unsupported())
}

pub(crate) fn virtual_files_from_clipboard() -> Option<Vec<crate::VirtualFile>> {
    None
}

pub(crate) fn can_paste_from_clipboard() -> bool {
    false
}

pub(crate) fn paste_from_clipboard(_folder: &Path) -> io::Result<bool> {
    Err(unsupported())
}

pub(crate) fn drag_out(_paths: &[PathBuf], _window: isize) -> io::Result<bool> {
    Err(unsupported())
}

pub(crate) fn file_operation(
    _op: FileOp,
    _sources: &[PathBuf],
    _dest_dir: &Path,
    _ui: OpUi,
    _control: &crate::Control,
) -> io::Result<OpOutcome> {
    Err(unsupported())
}

pub(crate) fn file_operation_each(_op: FileOp, _pairs: &[(PathBuf, PathBuf)], _ui: OpUi, _control: &crate::Control) -> io::Result<OpOutcome> {
    Err(unsupported())
}

pub(crate) fn network_entries() -> io::Result<Vec<String>> {
    Err(unsupported())
}

pub(crate) fn network_shares(_server: &str) -> io::Result<Vec<String>> {
    Err(unsupported())
}

pub(crate) fn mount_share(_server: &str, _share: &str) -> io::Result<std::path::PathBuf> {
    Err(unsupported())
}

pub(crate) fn log_in(_server: &str, _share: Option<&str>, _login: &crate::Login) -> io::Result<Option<std::path::PathBuf>> {
    Err(unsupported())
}

/// No process is ever started here.
pub(crate) enum Handle {}

pub(crate) fn wait(_process: Option<&Handle>, pause: std::time::Duration) -> bool {
    std::thread::sleep(pause);
    false
}

pub(crate) fn open(_path: &Path, _show: crate::Show) -> io::Result<Option<Handle>> {
    Err(unsupported())
}

pub(crate) fn start_elevated(_program: &Path, _arguments: &std::ffi::OsStr, _owner: isize) -> io::Result<Option<Handle>> {
    Err(unsupported())
}

pub(crate) fn open_with_dialog(_path: &Path) -> io::Result<()> {
    Err(unsupported())
}

pub(crate) fn properties(_path: &Path) -> io::Result<()> {
    Err(unsupported())
}

pub(crate) fn has_properties() -> bool {
    false
}

pub(crate) fn has_open_with() -> bool {
    false
}

pub(crate) fn reveal(_path: &Path) -> io::Result<()> {
    Err(unsupported())
}

pub(crate) fn start_in_front(mut command: std::process::Command) -> io::Result<()> {
    use std::process::Stdio;
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(drop)
}

pub(crate) fn is_elevated() -> bool {
    false
}

pub(crate) fn enable_backup_reading() -> io::Result<bool> {
    Ok(false)
}

pub(crate) mod registry {
    use std::io;

    pub(crate) fn get(_key: &str, _value: Option<&str>) -> Option<String> {
        None
    }

    pub(crate) fn set(_key: &str, _value: Option<&str>, _data: &str) -> io::Result<()> {
        Err(super::unsupported())
    }

    pub(crate) fn delete_value(_key: &str, _value: Option<&str>) -> io::Result<()> {
        Err(super::unsupported())
    }

    pub(crate) fn delete_tree(_key: &str) -> io::Result<()> {
        Err(super::unsupported())
    }

    pub(crate) fn associations_changed() {}
}

/// Checked, then renamed: no atomic way here yet (renameat2 / renamex_np
/// would be). Another case of the same name goes where the file system
/// finds the entry itself by it – not where it tells case apart and finds
/// another one.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let source = std::fs::symlink_metadata(from)?;
    if let Ok(there) = std::fs::symlink_metadata(to)
        && (there.dev(), there.ino()) != (source.dev(), source.ino())
    {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    std::fs::rename(from, to)
}
