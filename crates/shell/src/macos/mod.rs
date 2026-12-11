//! macOS backend: copy and move of its own ([`crate::copy`]), as on Linux –
//! without Finder's dialogs; the Finder's "Get Info" window as the
//! properties ([`crate::finder`]); the Trash through the Finder where it may,
//! else without it (`trash.rs`); files on the general pasteboard
//! (`pasteboard.rs`); icons as the Finder shows them (`icons.rs`) and
//! pictures of files as Quick Look makes them (`quicklook.rs`) and its
//! preview in the window (`preview.rs`); "Open With"
//! as the context menu with the Quick Actions and Services (`services.rs`)
//! and the chooser (`apps.rs`); the network – Bonjour,
//! `smbutil`, NetFS's mounts (`network.rs`, `bonjour.rs`, `netfs.rs`). What has
//! no backend here yet is [`crate::unsupported`]'s.

mod apps;
mod bonjour;
mod icons;
mod netfs;
mod network;
mod pasteboard;
mod preview;
mod quicklook;
mod services;
mod trash;

use std::io;
use std::path::{Path, PathBuf};

use crate::{FileOp, OpOutcome, OpUi};

// The rest: what is defined or named here takes precedence over what the
// glob brings.
pub(crate) use crate::unsupported::*;
pub(crate) use apps::{ShellMenu, has_open_with, open_with_dialog};
pub(crate) use icons::{folder_icon, icon_for_extension, icon_for_path, program_name};
pub(crate) use network::{log_in, mount_share, network_entries, network_shares};
pub(crate) use pasteboard::{clear_file_clipboard, clipboard_data, clipboard_formats, clipboard_sequence, copy_files_to_clipboard, files_from_clipboard};
pub(crate) use preview::PreviewPane;
pub(crate) use quicklook::{thumbnail, thumbnail_file};
pub(crate) use trash::{put_back, rename_no_replace, trash};

/// No dialogs on macOS (as on Linux): a name taken gets a free one, as
/// with [`OpUi::Silent`], and nothing is ever replaced.
pub(crate) fn file_operation(op: FileOp, sources: &[PathBuf], dest_dir: &Path, _ui: OpUi, control: &crate::Control) -> io::Result<OpOutcome> {
    crate::copy::file_operation(op, sources, dest_dir, control)
}

pub(crate) fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)], _ui: OpUi, control: &crate::Control) -> io::Result<OpOutcome> {
    crate::copy::file_operation_each(op, pairs, control)
}

/// The Finder's "Get Info" window, asked for on a thread of its own (the
/// Finder may take a moment); returns at once. With AppleScript where
/// Platzwart may control the Finder, else by the Finder's service.
pub(crate) fn properties(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    std::thread::Builder::new()
        .name("get-info".into())
        .spawn(move || {
            if !crate::finder::refused()
                && let Some(result) = crate::finder::unless_refused(crate::finder::get_info(&path))
            {
                return result;
            }
            services::show_info(&path)
        })
        .map(drop)
}

/// The Finder is always there.
pub(crate) fn has_properties() -> bool {
    true
}
