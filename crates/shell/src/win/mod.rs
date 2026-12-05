//! Windows backend (Win32 shell, GDI, clipboard) on top of `windows-sys`.

mod clipboard;
mod com;
mod context_menu;
mod drag;
mod fileop;
pub(crate) mod icon;
mod network;
mod path;
mod preview;
mod program;
mod thumbnail;

pub(crate) use context_menu::ShellMenu;
pub(crate) use drag::drag_out;
pub(crate) use preview::PreviewPane;
pub(crate) use program::program_name;
pub(crate) use clipboard::{
    clear_file_clipboard, clipboard_data, clipboard_formats, clipboard_sequence, copy_files_to_clipboard, files_from_clipboard,
};
pub(crate) use fileop::{file_operation, file_operation_each};
pub(crate) use icon::{folder_icon, icon_for_extension, icon_for_path};
pub(crate) use network::{network_entries, network_shares};
pub(crate) use thumbnail::thumbnail;
