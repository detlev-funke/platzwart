//! Windows backend (Win32 shell, GDI, clipboard) on top of `windows-sys`.

mod clipboard;
mod com;
mod context_menu;
mod drag;
mod drop_menu;
mod files;
mod fileop;
pub(crate) mod icon;
mod launch;
mod link;
mod network;
mod paste;
mod path;
mod preview;
mod program;
mod recycle;
pub(crate) mod registry;
mod thumbnail;

pub(crate) use launch::{
    Handle, enable_backup_reading, is_elevated, open, open_with_dialog, properties, start_elevated, start_in_front, wait,
};

pub(crate) use context_menu::ShellMenu;
pub(crate) use drag::drag_out;
pub(crate) use drop_menu::DropMenu;
pub(crate) use link::create_link;
pub(crate) use preview::PreviewPane;
pub(crate) use program::program_name;
pub(crate) use recycle::recycle;
pub(crate) use clipboard::{
    clear_file_clipboard, clipboard_data, clipboard_formats, clipboard_sequence, copy_files_to_clipboard, files_from_clipboard,
};
pub(crate) use fileop::{file_operation, file_operation_each};
pub(crate) use files::rename_no_replace;
pub(crate) use paste::{can_paste_from_clipboard, paste_from_clipboard, virtual_files_from_clipboard};
pub(crate) use icon::{folder_icon, icon_for_extension, icon_for_path};
pub(crate) use network::{log_in, mount_share, network_entries, network_shares};
pub(crate) use thumbnail::thumbnail;

/// Preview handlers show what Platzwart previews no other way.
pub(crate) fn thumbnail_file(_path: &std::path::Path, _size: u32) -> Option<std::path::PathBuf> {
    None
}

/// Every file has one (`SHObjectProperties`).
pub(crate) fn has_properties() -> bool {
    true
}

pub(crate) fn has_open_with() -> bool {
    true
}

/// The app starts explorer.exe itself, see `reveal` in its shell module.
pub(crate) fn reveal(_path: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Platzwart starts Explorer itself on Windows"))
}

/// Tests: an existing `path` with the long names the shell gives back – a
/// runner's %TEMP% may be written in 8.3 short names (`RUNNER~1`).
#[cfg(test)]
pub(crate) fn long_path(path: &std::path::Path) -> std::path::PathBuf {
    let full = std::fs::canonicalize(path).unwrap();
    let full = full.to_string_lossy();
    std::path::PathBuf::from(full.strip_prefix(r"\\?\").unwrap_or(&full))
}
