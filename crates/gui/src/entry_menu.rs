//! The context menu of files and folders (file list and folder tree), laid
//! out like Windows 11's: the everyday commands as a row of symbols on top
//! (cut, copy, paste, rename, delete), then opening, then Explorer's own
//! entries (also those of installed programs), then paths and archives,
//! "New" and the properties.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::NodeId;

use crate::model::{Command, CommandHandler};
use crate::shell;

/// What a menu is for.
pub struct Target {
    pub node: NodeId,
    pub is_dir: bool,
    /// A drive in "This PC": opening, its path and properties only.
    pub is_drive: bool,
    /// Offer "Pin to Quick access".
    pub can_pin: bool,
    /// For an archive (or a ZIP container like docx): the folder name to
    /// extract into.
    pub extract_to: Option<String>,
    /// An encrypted file GnuPG can open.
    pub decrypt: bool,
}

/// The menu for `target`. `explorer`: Explorer's entries for it (see
/// `explorer_menu::items`), shown as the second group.
pub fn build(
    menu: PopupMenu,
    target: Target,
    handler: CommandHandler,
    new_item: Option<PopupMenuItem>,
    explorer: Vec<PopupMenuItem>,
) -> PopupMenu {
    let node = target.node;
    let item = |label: &'static str, icon: IconName, command: Command| {
        let handler = handler.clone();
        PopupMenuItem::new(label).icon(Icon::new(icon)).on_click(move |_, window, cx| handler(command, node, window, cx))
    };
    let open_icon = if target.is_dir { IconName::FolderOpen } else { IconName::ExternalLink };
    if target.is_drive {
        let menu = menu
            .item(item(tr!("Open"), open_icon, Command::Open))
            .item(item(tr!("Copy as path"), IconName::ClipboardCopy, Command::CopyPath));
        return if shell::HAS_PROPERTIES {
            menu.separator().item(item(tr!("Properties"), IconName::Wrench, Command::Properties))
        } else {
            menu
        };
    }

    let mut menu = menu.item(symbol_row(node, target.is_dir, handler.clone())).separator();
    // Opening.
    menu = menu.item(item(tr!("Open"), open_icon, Command::Open));
    if !target.is_dir && shell::HAS_OPEN_WITH {
        menu = menu.item(item(tr!("Open with…"), IconName::AppWindow, Command::OpenWith));
    }
    menu = menu.item(item(shell::reveal_label(), IconName::FolderSearch, Command::Reveal));
    if target.is_dir && target.can_pin {
        menu = menu.item(item(tr!("Pin to Quick access"), IconName::Pin, Command::Pin));
    }
    menu = menu
        .item(item(tr!("Open in console"), IconName::SquareTerminal, Command::OpenConsole))
        .item(item(tr!("Open in terminal window"), IconName::AppWindow, Command::OpenTerminal));
    // Explorer's entries right below: what installed programs offer.
    if !explorer.is_empty() {
        menu = menu.separator();
        for entry in explorer {
            menu = if matches!(entry, PopupMenuItem::Separator) { menu.separator() } else { menu.item(entry) };
        }
    }
    // Paths and archives.
    menu = menu
        .separator()
        .item(item(tr!("Copy as path"), IconName::ClipboardCopy, Command::CopyPath))
        .item(item(tr!("Compress to archive…"), IconName::Archive, Command::Archive));
    if let Some(folder) = target.extract_to {
        let to_folder = {
            let handler = handler.clone();
            PopupMenuItem::new(tr!("Extract to “{name}”", name = folder))
                .icon(Icon::new(IconName::FolderInput))
                .on_click(move |_, window, cx| handler(Command::Extract { into_folder: true }, node, window, cx))
        };
        menu = menu.item(item(tr!("Extract here"), IconName::PackageOpen, Command::Extract { into_folder: false })).item(to_folder);
    }
    if target.decrypt {
        menu = menu.item(item(tr!("Decrypt …"), IconName::LockOpen, Command::Decrypt));
    }
    if target.is_dir {
        menu = menu.item(item(tr!("Rescan"), IconName::RefreshCw, Command::Rescan));
    }
    if let Some(new_item) = new_item {
        menu = menu.separator().item(new_item.icon(Icon::new(IconName::Plus)));
    }
    if shell::HAS_PROPERTIES {
        menu = menu.separator().item(item(tr!("Properties"), IconName::Wrench, Command::Properties));
    }
    menu
}

/// Cut, copy, (paste into a folder,) rename, delete: a row of symbols with
/// tooltips. "Rename" renames in place, or opens "Rename many" for several.
fn symbol_row(node: NodeId, is_dir: bool, handler: CommandHandler) -> PopupMenuItem {
    PopupMenuItem::element(move |_, _| {
        let button = |id: &'static str, icon: IconName, tooltip: &'static str, command: Command| {
            let handler = handler.clone();
            Button::new(id)
                .ghost()
                .small()
                .icon(Icon::new(icon))
                .tooltip(tooltip)
                .on_click(move |_, window, cx| handler(command, node, window, cx))
        };
        // Into the column of the item symbols, like Windows 11's row.
        h_flex()
            .ml(rems(-1.0))
            .gap_1()
            .child(button("menu-cut", IconName::Scissors, tr!("Cut"), Command::Cut))
            .child(button("menu-copy", IconName::Copy, tr!("Copy"), Command::Copy))
            .when(is_dir, |row| row.child(button("menu-paste", IconName::ClipboardPaste, tr!("Paste"), Command::Paste)))
            .child(button("menu-rename", IconName::Pencil, tr!("Rename"), Command::Rename))
            .child(button("menu-delete", IconName::Trash, tr!("Delete"), Command::Trash))
    })
}
