//! Fallbacks for platforms without a shell backend yet (macOS comes later).

use std::io;
use std::path::{Path, PathBuf};

use crate::{ClipboardFiles, FileOp, Icon, IconSize, OpOutcome, OpUi};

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

pub(crate) fn copy_files_to_clipboard(_paths: &[PathBuf], _cut: bool) -> io::Result<()> {
    Err(unsupported())
}

pub(crate) fn files_from_clipboard() -> Option<ClipboardFiles> {
    None
}

pub(crate) fn clear_file_clipboard() -> io::Result<bool> {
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
