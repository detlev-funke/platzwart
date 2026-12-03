//! The context menu of files and folders (file list and folder tree), laid
//! out like Windows 11's: the everyday commands as a row of symbols on top
//! (cut, copy, paste, rename, delete), then opening (with the programs the
//! user added), then Explorer's own entries (also those of installed
//! programs), then paths and archives, "New" and the properties.
//!
//! A right-click on an entry opens the menu about it (see `menu_custom`):
//! what is hidden there is left out here.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::*;
use platzwart_core::NodeId;

use crate::menu_custom::{self, Entry, Own};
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
    // One of Platzwart's own entries, unless hidden.
    let item = |own: Own, label: String, icon: IconName, command: Command| {
        let handler = handler.clone();
        (!menu_custom::own_hidden(own)).then(|| {
            menu_custom::item(Entry::own(own, label.clone()), label, Some(Icon::new(icon)), None)
                .on_click(move |_, window, cx| handler(command, node, window, cx))
        })
    };
    let simple = |own: Own, icon: IconName, command: Command| item(own, own.label(), icon, command);
    let open_icon = if target.is_dir { IconName::FolderOpen } else { IconName::ExternalLink };
    let mut items: Vec<Option<PopupMenuItem>> = Vec::new();
    if target.is_drive {
        items.push(simple(Own::Open, open_icon, Command::Open));
        items.push(simple(Own::CopyPath, IconName::ClipboardCopy, Command::CopyPath));
        if shell::HAS_PROPERTIES {
            items.push(Some(PopupMenuItem::separator()));
            items.push(simple(Own::Properties, IconName::Wrench, Command::Properties));
        }
        return fill(menu, items);
    }

    items.push(symbol_row(node, target.is_dir, handler.clone()));
    items.push(Some(PopupMenuItem::separator()));
    // Opening.
    items.push(simple(Own::Open, open_icon, Command::Open));
    if !target.is_dir && shell::HAS_OPEN_WITH {
        items.push(simple(Own::OpenWith, IconName::AppWindow, Command::OpenWith));
    }
    // The programs the user added.
    for (ix, program) in menu_custom::programs().into_iter().enumerate() {
        let handler = handler.clone();
        let label = tr!("Open with {name}", name = program.label);
        let picture = menu_custom::picture(&program.path);
        let icon = picture.is_none().then(|| Icon::new(IconName::AppWindow));
        items.push(Some(
            menu_custom::item(Entry::program(ix, label.clone()), label, icon, picture)
                .on_click(move |_, window, cx| handler(Command::RunProgram(ix), node, window, cx)),
        ));
    }
    items.push(simple(Own::Reveal, IconName::FolderSearch, Command::Reveal));
    if target.is_dir && target.can_pin {
        items.push(simple(Own::Pin, IconName::Pin, Command::Pin));
    }
    items.push(simple(Own::Console, IconName::SquareTerminal, Command::OpenConsole));
    items.push(simple(Own::Terminal, IconName::AppWindow, Command::OpenTerminal));
    // Explorer's entries right below: what installed programs offer.
    if !explorer.is_empty() {
        items.push(Some(PopupMenuItem::separator()));
        items.extend(explorer.into_iter().map(Some));
    }
    // Paths and archives.
    items.push(Some(PopupMenuItem::separator()));
    items.push(simple(Own::CopyPath, IconName::ClipboardCopy, Command::CopyPath));
    items.push(simple(Own::Archive, IconName::Archive, Command::Archive));
    if let Some(folder) = target.extract_to {
        items.push(simple(Own::ExtractHere, IconName::PackageOpen, Command::Extract { into_folder: false }));
        let label = tr!("Extract to “{name}”", name = folder);
        items.push(item(Own::ExtractTo, label, IconName::FolderInput, Command::Extract { into_folder: true }));
    }
    if target.decrypt {
        items.push(simple(Own::Decrypt, IconName::LockOpen, Command::Decrypt));
    }
    if target.is_dir {
        items.push(simple(Own::Rescan, IconName::RefreshCw, Command::Rescan));
    }
    if let Some(new_item) = new_item.filter(|_| !menu_custom::own_hidden(Own::New)) {
        items.push(Some(PopupMenuItem::separator()));
        items.push(Some(new_item.icon(Icon::new(IconName::Plus))));
    }
    if shell::HAS_PROPERTIES {
        items.push(Some(PopupMenuItem::separator()));
        items.push(simple(Own::Properties, IconName::Wrench, Command::Properties));
    }
    fill(menu, items)
}

/// `items` into `menu`, without what is hidden and without separators
/// that would then stand together.
fn fill(menu: PopupMenu, items: Vec<Option<PopupMenuItem>>) -> PopupMenu {
    items.into_iter().flatten().fold(menu, |menu, item| {
        if matches!(item, PopupMenuItem::Separator) { menu.separator() } else { menu.item(item) }
    })
}

/// Cut, copy, (paste into a folder,) rename, delete: a row of symbols with
/// tooltips. "Rename" renames in place, or opens "Rename many" for several.
/// Each can be hidden; with all of them hidden there is no row.
fn symbol_row(node: NodeId, is_dir: bool, handler: CommandHandler) -> Option<PopupMenuItem> {
    let symbols: Vec<(Own, &'static str, IconName, Command)> = [
        (Own::Cut, "menu-cut", IconName::Scissors, Command::Cut),
        (Own::Copy, "menu-copy", IconName::Copy, Command::Copy),
        (Own::Paste, "menu-paste", IconName::ClipboardPaste, Command::Paste),
        (Own::Rename, "menu-rename", IconName::Pencil, Command::Rename),
        (Own::Delete, "menu-delete", IconName::Trash, Command::Trash),
    ]
    .into_iter()
    .filter(|(own, ..)| (is_dir || *own != Own::Paste) && !menu_custom::own_hidden(*own))
    .collect();
    if symbols.is_empty() {
        return None;
    }
    Some(PopupMenuItem::element(move |_, _| {
        // Into the column of the item symbols, like Windows 11's row.
        h_flex().ml(rems(-1.0)).gap_1().children(symbols.iter().map(|&(own, id, icon, command)| {
            let handler = handler.clone();
            let button = Button::new(id)
                .ghost()
                .small()
                .icon(Icon::new(icon))
                .tooltip(own.label())
                .on_click(move |_, window, cx| handler(command, node, window, cx));
            menu_custom::symbol(own, button)
        }))
    }))
}
