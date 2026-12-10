//! The menu of a drop with the right mouse button (see `right_drag`), as in
//! Explorer: what to do with what was dropped into a folder – copy or move
//! it there, make links to it there (shortcuts on Windows), extract the
//! archives among it there (into the folder itself, or each into a new
//! folder of its own) – and, on Windows, what installed programs offer for
//! such a drop (7-Zip, WinRAR, Git …, see `explorer_menu::drop_items`).
//! "Cancel" – like Esc or a click elsewhere – does nothing.

use super::*;
use gpui_kit::component::menu::PopupMenu;

/// What the menu offers of Platzwart's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropChoice {
    Copy,
    Move,
    Link,
    /// The archives right into the folder.
    ExtractHere,
    /// Each archive into a new folder named after it.
    ExtractEach,
    Cancel,
}

impl DropChoice {
    /// For its entry's debug selector (`drop-menu-…`).
    fn key(self) -> &'static str {
        match self {
            DropChoice::Copy => "copy",
            DropChoice::Move => "move",
            DropChoice::Link => "link",
            DropChoice::ExtractHere => "extract-here",
            DropChoice::ExtractEach => "extract-each",
            DropChoice::Cancel => "cancel",
        }
    }
}

/// What was dropped where, for the menu.
pub(super) struct Dropped {
    /// The folder dropped into.
    dest: PathBuf,
    paths: Vec<PathBuf>,
    /// Those that are not in the folder already (what copying and moving
    /// take along).
    elsewhere: Vec<PathBuf>,
    /// The archives among them.
    archives: Vec<PathBuf>,
    app: WeakEntity<Platzwart>,
}

/// The menu, open.
pub(super) struct Open {
    pub(super) menu: Entity<PopupMenu>,
    /// Its top left corner: where it was dropped.
    position: Point<Pixels>,
    _dismissed: Subscription,
}

impl Open {
    /// The menu, drawn above everything else.
    pub(super) fn overlay(&self) -> AnyElement {
        deferred(anchored().position(self.position).snap_to_window_with_margin(px(8.)).child(self.menu.clone()))
            .with_priority(1)
            .into_any_element()
    }
}

impl Platzwart {
    /// Asks, where it was dropped, what to do with `paths` dropped into the
    /// folder `dest` – nothing to ask for a folder dropped into itself or
    /// below.
    pub(super) fn open_drop_menu(&mut self, dest: NodeId, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let dest = tree.borrow().path(dest);
        if paths.is_empty() || paths.iter().any(|p| dest.starts_with(p)) {
            return;
        }
        let elsewhere = paths.iter().filter(|p| p.parent() != Some(dest.as_path())).cloned().collect();
        let archives = paths.iter().filter(|p| platzwart_archive::ExtractKind::of(p).is_some()).cloned().collect();
        let dropped = Rc::new(Dropped { dest, paths, elsewhere, archives, app: cx.entity().downgrade() });
        let menu = PopupMenu::build(window, cx, move |menu, window, cx| fill(menu, dropped, window, cx));
        let id = menu.entity_id();
        let dismissed = cx.subscribe_in(&menu, window, move |this, _, _: &DismissEvent, _, cx| {
            if this.drop_menu.as_ref().is_some_and(|open| open.menu.entity_id() == id) {
                let open = this.drop_menu.take();
                // Not while its own subscription runs.
                cx.defer(move |_| drop(open));
                cx.notify();
            }
        });
        menu.focus_handle(cx).focus(window, cx);
        let position = window.mouse_position();
        self.drop_menu = Some(Open { menu, position, _dismissed: dismissed });
        cx.notify();
    }

    /// Does what was chosen in the menu of a drop.
    fn drop_choice(&mut self, choice: DropChoice, dropped: &Dropped, window: &mut Window, cx: &mut Context<Self>) {
        let dest = dropped.dest.clone();
        match choice {
            DropChoice::Copy | DropChoice::Move => {
                // The folder as it is in the tree now (it may be a new one).
                let Some(folder) = self.tree.as_ref().and_then(|tree| tree.whole().find_path(&dest)) else {
                    self.message = Some(tr!("{name}: not there any more", name = dest.display()).into());
                    return cx.notify();
                };
                let op = if choice == DropChoice::Move { FileOp::Move } else { FileOp::Copy };
                self.transfer(op, dropped.elsewhere.clone(), None, folder, false, cx);
            }
            DropChoice::Link => self.create_links(dropped.paths.clone(), dest, cx),
            DropChoice::ExtractHere => self.extract_into(dropped.archives.clone(), Some(dest), false, window, cx),
            DropChoice::ExtractEach => self.extract_into(dropped.archives.clone(), Some(dest), true, window, cx),
            DropChoice::Cancel => {}
        }
        cx.notify();
    }

    /// Makes a link to each of `paths` in `dest` (on Windows a shortcut), on
    /// a thread; what was made can be undone and comes out selected.
    fn create_links(&mut self, paths: Vec<PathBuf>, dest: PathBuf, cx: &mut Context<Self>) {
        let count = paths.len();
        let work = cx.background_executor().spawn({
            let dest = dest.clone();
            async move {
                let mut made = Vec::new();
                let mut failed = None;
                for path in &paths {
                    match platzwart_shell::create_link(path, &dest) {
                        Ok(link) => made.push(link),
                        Err(err) => failed = Some(format!("{}: {err}", path.display())),
                    }
                }
                (made, failed)
            }
        });
        cx.spawn(async move |this, cx| {
            let (made, failed) = work.await;
            this.update(cx, |this, cx| {
                let done = made.len();
                if done > 0 {
                    this.history.push(trn!(done, "Create {n} link", "Create {n} links"), undo::Entry::Created(made.clone()));
                }
                this.message = Some(match failed {
                    Some(error) => tr!("Not every link could be made: {error}", error = error),
                    None => trn!(count, "{n} link made in {dest}", "{n} links made in {dest}", dest = dest.display()),
                }
                .into());
                this.show_change(crate::own_change::created(&dest, &made), cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// The entries of the menu for `dropped` (again once the programs' entries
/// are read).
fn fill(menu: PopupMenu, dropped: Rc<Dropped>, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let item = |choice: DropChoice, label: String, icon: IconName, enabled: bool| {
        let dropped = dropped.clone();
        let key = choice.key();
        let shown = label.clone();
        PopupMenuItem::element(move |_, _| div().debug_selector(move || format!("drop-menu-{key}")).child(shown.clone()))
            .icon(Icon::new(icon))
            .accessibility_label(label)
            .disabled(!enabled)
            .on_click(move |_, window, cx| {
                let app = dropped.app.clone();
                app.update(cx, |this, cx| this.drop_choice(choice, &dropped, window, cx)).ok();
            })
    };
    let count = dropped.paths.len();
    let movable = !dropped.elsewhere.is_empty();
    let link = if cfg!(windows) {
        trn!(count, "Create shortcut here", "Create shortcuts here")
    } else {
        trn!(count, "Create link here", "Create links here")
    };
    let mut menu = menu
        .min_w(px(220.))
        .item(item(DropChoice::Copy, tr!("Copy here").into(), IconName::Copy, movable))
        .item(item(DropChoice::Move, tr!("Move here").into(), IconName::Scissors, movable))
        .item(item(DropChoice::Link, link, IconName::Link, true));
    if !dropped.archives.is_empty() {
        // "Fotos/" for one; "*/" – each into its own – for several.
        let folder = match dropped.archives.as_slice() {
            [one] => platzwart_archive::ExtractKind::stem(one),
            _ => "*".to_string(),
        };
        let into = tr!("Extract to “{name}”", name = format!("{folder}{}", std::path::MAIN_SEPARATOR));
        menu = menu
            .separator()
            .item(item(DropChoice::ExtractHere, tr!("Extract here").into(), IconName::PackageOpen, true))
            .item(item(DropChoice::ExtractEach, into, IconName::FolderInput, true));
    }
    let again = {
        let dropped = dropped.clone();
        move |menu, window: &mut Window, cx: &mut Context<PopupMenu>| fill(menu, dropped, window, cx)
    };
    let programs = crate::explorer_menu::drop_items(dropped.paths.clone(), dropped.dest.clone(), window, cx, again);
    if !programs.is_empty() {
        menu = menu.separator();
        for entry in programs {
            menu = if matches!(entry, PopupMenuItem::Separator) { menu.separator() } else { menu.item(entry) };
        }
    }
    menu.separator().item(item(DropChoice::Cancel, tr!("Cancel").into(), IconName::X, true))
}
