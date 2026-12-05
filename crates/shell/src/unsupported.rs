//! Fallbacks for platforms without a shell backend yet (macOS comes later).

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

pub(crate) fn drag_out(_paths: &[PathBuf], _window: isize) -> io::Result<bool> {
    Err(unsupported())
}

pub(crate) fn file_operation(
    _op: FileOp,
    _sources: &[PathBuf],
    _dest_dir: &Path,
    _ui: OpUi,
) -> io::Result<OpOutcome> {
    Err(unsupported())
}

pub(crate) fn file_operation_each(_op: FileOp, _pairs: &[(PathBuf, PathBuf)], _ui: OpUi) -> io::Result<OpOutcome> {
    Err(unsupported())
}

pub(crate) fn network_entries() -> io::Result<Vec<String>> {
    Err(unsupported())
}

pub(crate) fn network_shares(_server: &str) -> io::Result<Vec<String>> {
    Err(unsupported())
}
