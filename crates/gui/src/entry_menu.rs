//! The context menu of files and folders (Files panel and folder tree), laid
//! out like Windows 11's: the everyday commands as a row of symbols on top
//! (cut, copy, paste, rename, delete), then opening (with the programs the
//! user added), then paths and archives, then Explorer's own entries (also
//! those of installed programs), "New" and the properties.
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
    /// For archives (or ZIP containers like docx): the folder to extract
    /// into, as "Extract to" names it (see [`extract_folder`]).
    pub extract_to: Option<String>,
    /// An encrypted file GnuPG can open.
    pub decrypt: bool,
}

/// The folder "Extract to" names for `archives`: the one's own, with a
/// separator at its end ("Fotos\") – for several "*\": each into its own
/// (as 7-Zip says it). `None` for none.
pub fn extract_folder<P: AsRef<std::path::Path>>(archives: &[P]) -> Option<String> {
    let folder = match archives {
        [] => return None,
        [one] => platzwart_archive::ExtractKind::stem(one.as_ref()),
        _ => "*".to_string(),
    };
    Some(format!("{folder}{}", std::path::MAIN_SEPARATOR))
}

/// The menu for `target`. `explorer`: Explorer's entries for it (see
/// `explorer_menu::items`), shown below paths and archives.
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
        if shell::has_properties() {
            items.push(Some(PopupMenuItem::separator()));
            items.push(simple(Own::Properties, IconName::Wrench, Command::Properties));
        }
        return fill(menu, items);
    }

    items.push(symbol_row(node, target.is_dir, handler.clone()));
    items.push(Some(PopupMenuItem::separator()));
    // Opening.
    items.push(simple(Own::Open, open_icon, Command::Open));
    if !target.is_dir && shell::has_open_with() {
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
    // Paths and archives.
    items.push(Some(PopupMenuItem::separator()));
    items.push(simple(Own::CopyPath, IconName::ClipboardCopy, Command::CopyPath));
    items.push(simple(Own::Archive, IconName::Archive, Command::Archive));
    if let Some(folder) = target.extract_to {
        items.push(simple(Own::ExtractHere, IconName::PackageOpen, Command::Extract { into_folder: false }));
        let label = tr!("Extract to “{name}”", name = folder);
        items.push(item(Own::ExtractTo, label, IconName::FolderInput, Command::Extract { into_folder: true }));
        items.push(simple(Own::Test, IconName::ShieldCheck, Command::TestArchives));
    }
    if target.decrypt {
        items.push(simple(Own::Decrypt, IconName::LockOpen, Command::Decrypt));
    }
    if target.is_dir {
        items.push(simple(Own::Rescan, IconName::RefreshCw, Command::Rescan));
    }
    // Then Explorer's entries: what installed programs offer.
    if !explorer.is_empty() {
        items.push(Some(PopupMenuItem::separator()));
        items.extend(explorer.into_iter().map(Some));
    }
    if let Some(new_item) = new_item.filter(|_| !menu_custom::own_hidden(Own::New)) {
        items.push(Some(PopupMenuItem::separator()));
        items.push(Some(new_item.icon(Icon::new(IconName::Plus))));
    }
    if shell::has_properties() {
        items.push(Some(PopupMenuItem::separator()));
        items.push(simple(Own::Properties, IconName::Wrench, Command::Properties));
    }
    fill(menu, items)
}

/// The menu of the empty area beside the entries, about the folder shown –
/// like Explorer's: "New" first, pasting into it, console and terminal
/// there, its path, reading it again, its properties.
pub fn background(menu: PopupMenu, folder: NodeId, handler: CommandHandler, new_item: PopupMenuItem) -> PopupMenu {
    let item = |own: Own, icon: IconName, command: Command| {
        let handler = handler.clone();
        (!menu_custom::own_hidden(own)).then(|| {
            let label = own.label();
            menu_custom::item(Entry::own(own, label.clone()), label, Some(Icon::new(icon)), None)
                .on_click(move |_, window, cx| handler(command, folder, window, cx))
        })
    };
    let mut items = vec![
        (!menu_custom::own_hidden(Own::New)).then(|| new_item.icon(Icon::new(IconName::Plus))),
        Some(PopupMenuItem::separator()),
        item(Own::Paste, IconName::ClipboardPaste, Command::Paste),
        Some(PopupMenuItem::separator()),
        item(Own::Console, IconName::SquareTerminal, Command::OpenConsole),
        item(Own::Terminal, IconName::AppWindow, Command::OpenTerminal),
        item(Own::CopyPath, IconName::ClipboardCopy, Command::CopyPath),
        item(Own::Rescan, IconName::RefreshCw, Command::Rescan),
    ];
    if shell::has_properties() {
        items.push(Some(PopupMenuItem::separator()));
        items.push(item(Own::Properties, IconName::Wrench, Command::Properties));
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

#[cfg(test)]
mod tests {
    use super::{Target, build};
    use crate::menu_custom::{self, Entry, Own};
    use crate::shell;
    use gpui_kit::component::menu::ContextMenuExt as _;
    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Render, Styled as _, TestAppContext,
        Window, div, px, size,
    };
    use std::rc::Rc;

    struct Root;

    impl Render for Root {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(div().id("trigger").debug_selector(|| "trigger".into()).size(px(200.)).context_menu(|menu, _, _| {
                    let target =
                        Target { node: 0, is_dir: false, is_drive: false, can_pin: false, extract_to: Some("Bilder".into()), decrypt: false };
                    let explorer = vec![menu_custom::item(Entry::explorer("Senden an", None), "Senden an", None, None)];
                    build(menu, target, Rc::new(|_, _, _, _| {}), None, explorer)
                }))
                .child(menu_custom::overlay(window))
        }
    }

    /// Opening, then paths and archives, then Explorer's entries, then the
    /// properties – top to bottom (in a window never shown).
    #[gpui_kit::test]
    fn archives_above_explorer(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|_, _| Root);
        cx.simulate_resize(size(px(800.), px(900.)));
        cx.run_until_parked();
        let trigger = cx.debug_bounds("trigger").expect("trigger drawn").center();
        cx.simulate_mouse_down(trigger, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(trigger, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();

        let mut order = vec![Own::Terminal.label(), Own::CopyPath.label(), Own::Archive.label(), Own::ExtractHere.label()];
        order.push("Senden an".into());
        if shell::has_properties() {
            order.push(Own::Properties.label());
        }
        let tops: Vec<_> = order
            .iter()
            .map(|label| {
                let selector: &'static str = format!("menu-entry-{label}").leak();
                cx.debug_bounds(selector).unwrap_or_else(|| panic!("{label} in the menu")).top()
            })
            .collect();
        assert!(tops.windows(2).all(|pair| pair[0] < pair[1]), "{order:?} top to bottom: {tops:?}");
    }
}
