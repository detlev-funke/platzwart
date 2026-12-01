//! Main window: toolbar with address and search, a dock area holding the
//! panels (Ordner, Dateien, Treemap), and the status bar.
//!
//! All local drives are scanned as soon as the window opens; every panel
//! shows the partial result and grows with it.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{DockArea, DockLayout, DockPlacement, DockSkin, PanelId, panel_handle};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::table::TableState;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::*;
use platzwart_core::browse::{self, DriveInfo};
use platzwart_core::search::{self, ContentSearch, Exclusions, Query, SearchOptions};
use platzwart_core::tree::NO_NODE;
use platzwart_archive::{ArchiveSpec, Progress as ArchiveProgress};
use platzwart_core::{FsTree, NodeId, Scanner, format, scan};

use crate::archive_dialog::{self, ArchiveForm, ArchiveJob};
use crate::file_list::{FileList, ListMode};
use crate::files_panel::FilesPanel;
use crate::folder_tree::{FolderEvent, FolderTree};
use crate::model::{self, Command, CommandHandler, DropHandler, DropTarget, SharedTree};
use crate::icons::IconCache;
use crate::shell;
use platzwart_shell::{FileOp, OpUi};
use crate::treemap_view::{TreemapEvent, TreemapView};

/// How often scan results and search hits are pulled into the views.
const TICK: Duration = Duration::from_millis(150);
/// Time per tick spent applying scan results, so the UI stays responsive.
const APPLY_BUDGET: Duration = Duration::from_millis(30);
const SEARCH_DELAY: Duration = Duration::from_millis(300);
const MAX_NAME_HITS: usize = 50_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelKind {
    Folders,
    Files,
    Treemap,
}

/// Where a navigation came from, so that view is not updated again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    FolderTree,
    Treemap,
    Other,
}

#[derive(Clone, Copy, Default)]
struct SearchFlags {
    regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    contents: bool,
    flat: bool,
}

struct ActiveSearch {
    scope: NodeId,
    hits: Vec<NodeId>,
    contents: Option<ContentSearch>,
    summary: String,
}

struct SearchFields {
    line: Entity<InputState>,
    terms: Entity<TextareaState>,
    extensions: Entity<InputState>,
    names: Entity<InputState>,
    min_size: Entity<InputState>,
    max_size: Entity<InputState>,
}

pub struct Platzwart {
    tree: Option<SharedTree>,
    main_scan: Option<Scanner>,
    rescans: Vec<Scanner>,
    drives: Vec<DriveInfo>,
    scanned_drives: usize,
    scan_time: Option<Duration>,
    scan_cancelled: bool,
    last_version: u64,

    address: Entity<InputState>,
    fields: SearchFields,
    flags: SearchFlags,
    search_expanded: bool,
    search: Option<ActiveSearch>,
    pending_search: Option<Task<()>>,

    dock: Entity<DockArea>,
    folders: Entity<FolderTree>,
    files_table: Entity<TableState<FileList>>,
    files: Entity<FilesPanel>,
    treemap: Entity<TreemapView>,

    /// The folder whose contents the list shows.
    current: NodeId,
    message: Option<SharedString>,
    /// Entries hidden from every view (and prefilled when archiving).
    exclusions: Option<Rc<Exclusions>>,
    archive_jobs: Vec<ArchiveJob>,
    _ticker: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Platzwart {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Pfad"));
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let fields = SearchFields {
            line: input("Suchen (Name; * und ? erlaubt)", window, cx),
            terms: cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 10)),
            extensions: input("z. B. tmp, log, bak", window, cx),
            names: input("z. B. node_modules, .git", window, cx),
            min_size: input("z. B. 1 MB", window, cx),
            max_size: input("z. B. 2 GB", window, cx),
        };

        let folders = cx.new(FolderTree::new);
        let files_table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
        let files = cx.new(|cx| FilesPanel::new(files_table.clone(), cx));
        let treemap = cx.new(TreemapView::new);

        // Context menus, shortcuts and drops in the panels call back into the app.
        let weak = cx.entity().downgrade();
        let command: CommandHandler = Rc::new({
            let weak = weak.clone();
            move |command, node, window, cx| {
                weak.update(cx, |this, cx| this.run_command(command, node, window, cx)).ok();
            }
        });
        let drop: DropHandler = Rc::new(move |target, paths, window, cx| {
            weak.update(cx, |this, cx| this.dropped(target, paths, window, cx)).ok();
        });
        let icons = IconCache::shared();
        folders.update(cx, |f, _| {
            f.set_handlers(command.clone(), drop.clone());
            f.set_icons(icons.clone());
        });
        files_table.update(cx, |t, _| t.delegate_mut().set_icons(icons));
        let drop_for_files = drop.clone();
        files_table.update(cx, |t, _| t.delegate_mut().set_handlers(command.clone(), drop));
        files.update(cx, |f, _| {
            f.set_command_handler(command);
            f.set_drop_handler(drop_for_files);
        });

        let dock = cx.new(|cx| DockArea::new("platzwart", Some(1), window, cx).with_renderer(DockSkin::new(cx)));
        dock.update(cx, |area, cx| {
            area.set_center(DockLayout::tabs().panel_view(panel_handle(files.clone()), cx), window, cx);
            area.set_dock(
                DockPlacement::Left,
                DockLayout::tabs().panel_view(panel_handle(folders.clone()), cx),
                window,
                cx,
            );
            area.set_dock(
                DockPlacement::Right,
                DockLayout::tabs().panel_view(panel_handle(treemap.clone()), cx),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Left, px(340.), window, cx);
            area.set_dock_size(DockPlacement::Right, px(440.), window, cx);
        });

        let mut subscriptions = vec![
            cx.observe(&files_table, |_, _, cx| cx.notify()),
            cx.subscribe_in(&folders, window, |this, _, event: &FolderEvent, window, cx| {
                let FolderEvent::Selected(node) = event;
                this.open_folder(*node, Origin::FolderTree, window, cx);
            }),
            cx.subscribe_in(&address, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.go_to_typed_path(window, cx);
                }
            }),
            cx.subscribe_in(&treemap, window, |this, _, event: &TreemapEvent, window, cx| match *event {
                TreemapEvent::Zoom(node) => this.open_folder(node, Origin::Treemap, window, cx),
                TreemapEvent::Select(node) => {
                    let Some(parent) = this.parent_of(node) else { return };
                    if parent != this.current {
                        this.open_folder(parent, Origin::Treemap, window, cx);
                    }
                    this.select_in_list(node, cx);
                }
            }),
        ];
        for input in [&fields.line, &fields.extensions, &fields.names, &fields.min_size, &fields.max_size] {
            subscriptions.push(cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => this.schedule_search(window, cx),
                    InputEvent::PressEnter { .. } => this.run_search(cx),
                    _ => {}
                }
            }));
        }
        subscriptions.push(cx.subscribe_in(&fields.terms, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::Change = event {
                this.schedule_search(window, cx);
            }
        }));

        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        });

        let mut app = Self {
            tree: None,
            main_scan: None,
            rescans: Vec::new(),
            drives: Vec::new(),
            scanned_drives: 0,
            scan_time: None,
            scan_cancelled: false,
            last_version: 0,
            address,
            fields,
            flags: SearchFlags::default(),
            search_expanded: false,
            search: None,
            pending_search: None,
            dock,
            folders,
            files_table,
            files,
            treemap,
            current: 0,
            message: None,
            exclusions: None,
            archive_jobs: Vec::new(),
            _ticker: ticker,
            _subscriptions: subscriptions,
        };
        app.start_scan(window, cx);
        window.focus(&app.folders.focus_handle(cx), cx);
        app
    }

    // --- scanning ------------------------------------------------------------

    fn start_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drives = browse::drives();
        let (roots, excluded) = browse::scan_roots();
        self.scanned_drives = roots.len();
        let (tree, scanner) = scan::start(roots, excluded);
        let tree: SharedTree = Rc::new(std::cell::RefCell::new(tree));

        self.main_scan = Some(scanner);
        self.rescans.clear();
        self.scan_time = None;
        self.scan_cancelled = false;
        self.search = None;
        self.message = None;
        self.last_version = 0;
        self.tree = Some(tree.clone());
        self.current = 0;

        self.folders.update(cx, |f, cx| f.set_tree(tree.clone(), cx));
        self.files_table.update(cx, |t, cx| {
            t.delegate_mut().set_tree(tree.clone());
            t.refresh(cx);
            cx.notify();
        });
        let drives = self.drives.clone();
        self.files.update(cx, |f, cx| f.set_tree(tree.clone(), drives, cx));
        self.treemap.update(cx, |t, cx| t.set_tree(tree, cx));
        self.set_address(0, window, cx);
        cx.notify();
    }

    fn cancel_scan(&mut self, cx: &mut Context<Self>) {
        if let Some(scanner) = self.main_scan.take() {
            scanner.cancel();
            self.scan_time = Some(scanner.elapsed());
            self.scan_cancelled = true;
        }
        cx.notify();
    }

    fn rescan(&mut self, dirs: &[NodeId], cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if let Some(scanner) = scan::rescan(&mut tree.borrow_mut(), dirs) {
            self.rescans.push(scanner);
        }
        self.tick(cx);
    }

    /// Pull scan results and search hits into the views.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let mut busy = false;

        if let Some(scanner) = &mut self.main_scan {
            busy = true;
            if scanner.drain_into(&mut tree.borrow_mut(), APPLY_BUDGET) {
                self.scan_time = Some(scanner.elapsed());
                self.main_scan = None;
            }
        }
        self.rescans.retain_mut(|scanner| {
            busy = true;
            !scanner.drain_into(&mut tree.borrow_mut(), APPLY_BUDGET)
        });

        if !self.archive_jobs.is_empty() {
            busy = true;
        }

        let mut hits_changed = false;
        if let Some(active) = &mut self.search
            && let Some(contents) = &mut active.contents
        {
            busy = true;
            let before = active.hits.len();
            let finished = contents.drain(&mut active.hits);
            hits_changed = active.hits.len() != before;
            if finished {
                let (searched, _) = contents.progress();
                active.summary = format!(
                    "{} Treffer in {} durchsuchten Dateien",
                    format::count(active.hits.len() as u64),
                    format::count(searched)
                );
                active.contents = None;
            }
        }
        if hits_changed {
            self.apply_search_filter(cx);
        }

        let version = tree.borrow().version();
        if version != self.last_version {
            self.last_version = version;
            self.folders.update(cx, |f, cx| f.refresh(cx));
            self.files_table.update(cx, |t, cx| {
                t.delegate_mut().rebuild();
                cx.notify();
            });
            self.treemap.update(cx, |_, cx| cx.notify());
            busy = true;
        }
        if busy {
            cx.notify();
        }
    }

    // --- navigation ----------------------------------------------------------

    fn parent_of(&self, node: NodeId) -> Option<NodeId> {
        let tree = self.tree.as_ref()?.borrow();
        let parent = tree.node(node).parent;
        (parent != NO_NODE).then_some(parent)
    }

    fn open_folder(&mut self, node: NodeId, origin: Origin, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if !tree.borrow().node(node).is_dir() {
            return;
        }
        self.current = node;
        let flat = self.flags.flat && self.search.is_some();
        self.files_table.update(cx, |t, cx| {
            if !flat {
                t.delegate_mut().set_mode(ListMode::Folder(node));
                t.refresh(cx);
            }
            t.scroll_to_row(0, cx);
            cx.notify();
        });
        if origin != Origin::FolderTree {
            self.folders.update(cx, |f, cx| f.reveal(node, cx));
        }
        if origin != Origin::Treemap {
            self.treemap.update(cx, |t, cx| t.show(node, cx));
        }
        self.set_address(node, window, cx);
        cx.notify();
    }

    fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(parent) = self.parent_of(self.current) {
            let from = self.current;
            self.open_folder(parent, Origin::Other, window, cx);
            self.select_in_list(from, cx);
        }
    }

    fn set_address(&self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let text = {
            let tree = tree.borrow();
            if node == tree.root() { tree.display_name(node).to_string() } else { tree.path(node).display().to_string() }
        };
        self.address.update(cx, |input, cx| input.set_value(text, window, cx));
    }

    fn go_to_typed_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let text = self.address.read(cx).value().trim().to_string();
        let found = {
            let tree = tree.borrow();
            if text.is_empty() || text == tree.display_name(tree.root()) {
                Some(tree.root())
            } else {
                tree.find_path(&PathBuf::from(&text))
            }
        };
        match found {
            Some(node) if tree.borrow().node(node).is_dir() => self.open_folder(node, Origin::Other, window, cx),
            Some(node) => {
                if let Some(parent) = self.parent_of(node) {
                    self.open_folder(parent, Origin::Other, window, cx);
                    self.select_in_list(node, cx);
                }
            }
            None => {
                self.message = Some(format!("„{text}“ nicht gefunden (noch nicht gescannt?)").into());
                cx.notify();
            }
        }
    }

    fn select_in_list(&mut self, node: NodeId, cx: &mut Context<Self>) {
        self.files_table.update(cx, |t, cx| {
            t.delegate_mut().select_only(node);
            if let Some(row) = t.delegate().row_of(node) {
                t.scroll_to_row(row, cx);
            }
            cx.notify();
        });
        self.treemap.update(cx, |t, cx| t.highlight(Some(node), cx));
    }

    /// Double-click or Enter: open folders here, files with their program.
    fn activate(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let (is_dir, path) = {
            let tree = tree.borrow();
            (tree.node(node).is_dir(), tree.path(node))
        };
        if is_dir {
            self.open_folder(node, Origin::Other, window, cx);
        } else {
            shell::open(&path, cx);
        }
    }

    // --- commands ------------------------------------------------------------

    /// The entries a command on `node` applies to: the list selection if
    /// `node` is part of it, else just `node`.
    fn targets(&self, node: NodeId, cx: &App) -> Vec<NodeId> {
        let selection = self.files_table.read(cx).delegate().selection();
        if selection.contains(&node) { selection } else { vec![node] }
    }

    fn run_command(&mut self, command: Command, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let path = tree.borrow().path(node);
        let targets = self.targets(node, cx);
        let paths: Vec<PathBuf> = targets.iter().map(|&n| tree.borrow().path(n)).collect();
        match command {
            Command::Open => self.activate(node, window, cx),
            Command::Up => self.go_up(window, cx),
            Command::OpenWith => shell::open_with(&path),
            Command::Reveal => shell::reveal(&path, cx),
            Command::CopyPath => {
                let text: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n")));
                self.message = Some(format!("{} Pfad(e) kopiert", paths.len()).into());
            }
            Command::Properties => shell::properties(&path),
            Command::Rename => self.open_rename_dialog(node, window, cx),
            Command::Pin => self.folders.update(cx, |f, cx| f.pin(&path, cx)),
            Command::Rescan => self.rescan(&[node], cx),
            Command::Trash => self.trash(&targets, window, cx),
            Command::Copy | Command::Cut => {
                let cut = command == Command::Cut;
                self.message = Some(match platzwart_shell::copy_files_to_clipboard(&paths, cut) {
                    Ok(()) if cut => format!("{} Element(e) ausgeschnitten – mit Strg+V einfügen", paths.len()),
                    Ok(()) => format!("{} Element(e) kopiert – mit Strg+V einfügen", paths.len()),
                    Err(err) => format!("Zwischenablage: {err}"),
                }
                .into());
            }
            Command::Paste => {
                // Into the folder itself, or into the folder a file sits in.
                let dest = if tree.borrow().node(node).is_dir() { node } else { tree.borrow().node(node).parent };
                match platzwart_shell::files_from_clipboard() {
                    Some(files) => {
                        let op = if files.cut { FileOp::Move } else { FileOp::Copy };
                        self.transfer(op, files.paths, dest, files.cut, cx);
                    }
                    None => self.message = Some("Keine Dateien in der Zwischenablage".into()),
                }
            }
            Command::Archive => {
                self.open_archive_dialog(&targets, window, cx);
            }
        }
        cx.notify();
    }

    /// Copy or move `sources` into `dest` with Explorer's own progress and
    /// conflict dialogs, then read the touched folders again.
    fn transfer(&mut self, op: FileOp, sources: Vec<PathBuf>, dest: NodeId, clear_clipboard: bool, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if sources.is_empty() {
            return;
        }
        let dest_path = tree.borrow().path(dest);
        // Folders whose contents change: the target, and for a move the sources' folders.
        let mut affected = vec![dest];
        if op == FileOp::Move {
            let tree = tree.borrow();
            affected.extend(sources.iter().filter_map(|s| s.parent().and_then(|p| tree.find_path(p))));
        }
        let count = sources.len();
        let verb = if op == FileOp::Move { "Verschiebe" } else { "Kopiere" };
        self.message = Some(format!("{verb} {count} Element(e) nach {} …", dest_path.display()).into());

        let work = cx.background_executor().spawn({
            let dest_path = dest_path.clone();
            async move { platzwart_shell::file_operation(op, &sources, &dest_path, OpUi::Explorer) }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                this.message = Some(match result {
                    Ok(outcome) if outcome.aborted => "Vorgang abgebrochen".to_string(),
                    Ok(_) => {
                        if clear_clipboard {
                            let _ = platzwart_shell::clear_file_clipboard();
                        }
                        let done = if op == FileOp::Move { "verschoben" } else { "kopiert" };
                        format!("{count} Element(e) nach {} {done}", dest_path.display())
                    }
                    Err(err) => format!("Fehler: {err}"),
                }
                .into());
                this.rescan(&affected, cx);
            })
            .ok();
        })
        .detach();
    }

    fn trash(&mut self, targets: &[NodeId], window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let mut done = 0;
        for &node in targets {
            if tree.borrow().node(node).parent == tree.borrow().root() {
                continue; // Never a whole drive.
            }
            let path = tree.borrow().path(node);
            match shell::trash(&path) {
                Ok(()) => {
                    tree.borrow_mut().remove(node);
                    done += 1;
                }
                Err(err) => {
                    self.message = Some(format!("Löschen fehlgeschlagen: {}: {err}", path.display()).into());
                }
            }
        }
        if done > 0 {
            self.message = Some(format!("{done} Element(e) in den Papierkorb verschoben").into());
            if tree.borrow().ancestors_and_self(self.current).any(|a| tree.borrow().node(a).removed) {
                let alive = tree.borrow().ancestors_and_self(self.current).find(|&a| !tree.borrow().node(a).removed);
                if let Some(alive) = alive {
                    self.open_folder(alive, Origin::Other, window, cx);
                }
            }
            self.tick(cx);
        }
    }

    /// Explorer's rule: same drive moves, another drive copies; Strg forces
    /// copy, Umschalt forces move.
    fn dropped(&mut self, target: DropTarget, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let DropTarget::Folder(dest) = target;
        let dest_path = tree.borrow().path(dest);
        // Dropping something into the folder it already is in does nothing.
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.parent() != Some(dest_path.as_path())).collect();
        if paths.is_empty() || paths.iter().any(|p| dest_path.starts_with(p)) {
            return;
        }
        let modifiers = window.modifiers();
        let same_drive = paths.iter().all(|p| p.components().next() == dest_path.components().next());
        let op = if modifiers.control {
            FileOp::Copy
        } else if modifiers.shift || same_drive {
            FileOp::Move
        } else {
            FileOp::Copy
        };
        self.transfer(op, paths, dest, false, cx);
    }

    fn open_rename_dialog(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if tree.borrow().node(node).parent == tree.borrow().root() {
            return; // Drives are not renamed here.
        }
        let name = tree.borrow().name(node).to_string();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let weak = cx.entity().downgrade();

        let confirm = {
            let (input, weak) = (input.clone(), weak.clone());
            Rc::new(move |window: &mut Window, cx: &mut App| {
                let new_name = input.read(cx).value().to_string();
                weak.update(cx, |this, cx| this.finish_rename(node, &new_name, window, cx)).ok();
                window.close_dialog(cx);
            })
        };
        let enter = confirm.clone();
        let subscription = cx.subscribe_in(&input, window, move |_, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                enter(window, cx);
            }
        });
        self._subscriptions.push(subscription);

        let dialog_input = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let ok = confirm.clone();
            dialog
                .title("Umbenennen")
                .w(px(420.))
                .child(Input::new(&dialog_input))
                .footer(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child(Button::new("rename-cancel").label("Abbrechen").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("rename-ok").primary().label("Umbenennen").on_click(move |_, window, cx| ok(window, cx))),
                )
        });
        window.focus(&input.focus_handle(cx), cx);
    }

    fn finish_rename(&mut self, node: NodeId, new_name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let path = tree.borrow().path(node);
        if path.file_name().is_some_and(|n| n == new_name) {
            return;
        }
        match shell::rename(&path, new_name) {
            Ok(_) => {
                tree.borrow_mut().rename(node, new_name.trim());
                self.message = Some(format!("Umbenannt in „{}“", new_name.trim()).into());
                self.tick(cx);
                if node == self.current {
                    self.set_address(node, window, cx);
                }
            }
            Err(err) => self.message = Some(format!("Umbenennen fehlgeschlagen: {err}").into()),
        }
        cx.notify();
    }

    // --- search --------------------------------------------------------------

    fn schedule_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_search = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            this.update(cx, |this, cx| this.run_search(cx)).ok();
        }));
    }

    fn search_options(&self, cx: &App) -> (SearchOptions, Exclusions) {
        let terms = if self.search_expanded {
            self.fields.terms.read(cx).value().lines().map(String::from).collect()
        } else {
            vec![self.fields.line.read(cx).value().to_string()]
        };
        let options = SearchOptions {
            terms,
            regex: self.flags.regex,
            case_sensitive: self.flags.case_sensitive,
            whole_word: self.flags.whole_word,
            contents: self.flags.contents,
        };
        // Exclusions apply whether or not the panel is open, and without terms.
        let value = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let exclusions = Exclusions {
            extensions: Exclusions::parse_extensions(&value(&self.fields.extensions)),
            names: Exclusions::parse_names(&value(&self.fields.names)),
            min_size: model::parse_size(&value(&self.fields.min_size)),
            max_size: model::parse_size(&value(&self.fields.max_size)),
        };
        (options, exclusions)
    }

    /// Hide excluded entries in tree and list (also without a search).
    fn apply_exclusions(&mut self, exclusions: Exclusions, cx: &mut Context<Self>) {
        let active = (!exclusions.is_empty()).then(|| Rc::new(exclusions));
        if active.as_deref().map(exclusions_key) == self.exclusions.as_deref().map(exclusions_key) {
            return;
        }
        self.exclusions = active.clone();
        self.folders.update(cx, |f, cx| f.set_exclusions(active.clone(), cx));
        self.files_table.update(cx, |t, cx| {
            t.delegate_mut().set_exclusions(active);
            cx.notify();
        });
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.pending_search = None;
        let Some(tree) = self.tree.clone() else { return };
        let (options, exclusions) = self.search_options(cx);
        self.apply_exclusions(exclusions.clone(), cx);
        let query = match Query::new(&options) {
            Ok(Some(query)) => query,
            Ok(None) => return self.clear_search(cx),
            Err(err) => {
                self.message = Some(format!("Ungültiger regulärer Ausdruck: {err}").into());
                return cx.notify();
            }
        };
        let scope = self.search.as_ref().map_or(self.current, |s| s.scope);
        let scope_name = tree.borrow().display_name(scope).to_string();

        let active = if options.contents {
            let files = search::files_below(&tree.borrow(), scope, &exclusions);
            let summary = format!("Durchsuche {} Dateien in {scope_name} …", format::count(files.len() as u64));
            ActiveSearch { scope, hits: Vec::new(), contents: Some(search::search_contents(files, &query)), summary }
        } else {
            let hits = search::find_by_name(&tree.borrow(), scope, &query, &exclusions, MAX_NAME_HITS);
            let more = if hits.len() >= MAX_NAME_HITS { " (gekürzt)" } else { "" };
            let summary = format!("{} Treffer in {scope_name}{more}", format::count(hits.len() as u64));
            ActiveSearch { scope, hits, contents: None, summary }
        };
        self.search = Some(active);
        self.apply_search_filter(cx);
    }

    /// Restrict tree and list to the hits (or show them flat).
    fn apply_search_filter(&mut self, cx: &mut Context<Self>) {
        let (Some(tree), Some(active)) = (self.tree.clone(), &self.search) else { return };
        let visible = Rc::new(search::with_ancestors(&tree.borrow(), &active.hits));
        let flat = self.flags.flat;
        let hits = active.hits.clone();
        let current = self.current;
        self.folders.update(cx, |f, cx| f.set_filter(Some(visible.clone()), cx));
        self.files_table.update(cx, |t, cx| {
            let list = t.delegate_mut();
            let mode = if flat { ListMode::Flat(hits) } else { ListMode::Folder(current) };
            let refresh = std::mem::discriminant(list.mode()) != std::mem::discriminant(&mode);
            list.set_filter(Some(visible));
            list.set_mode(mode);
            if refresh {
                t.refresh(cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.pending_search = None;
        let current = self.current;
        self.folders.update(cx, |f, cx| f.set_filter(None, cx));
        self.files_table.update(cx, |t, cx| {
            let list = t.delegate_mut();
            let refresh = matches!(list.mode(), ListMode::Flat(_));
            list.set_filter(None);
            list.set_mode(ListMode::Folder(current));
            if refresh {
                t.refresh(cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn reset_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let f = &self.fields;
        for input in [&f.line, &f.extensions, &f.names, &f.min_size, &f.max_size] {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        f.terms.update(cx, |i, cx| i.set_value("", window, cx));
        self.apply_exclusions(Exclusions::default(), cx);
        self.clear_search(cx);
    }

    // --- archive -----------------------------------------------------------------

    fn open_archive_dialog(&mut self, targets: &[NodeId], window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let (entries, total): (Vec<PathBuf>, u64) = {
            let tree = tree.borrow();
            let entries = targets.iter().filter(|&&n| tree.node(n).parent != tree.root()).map(|&n| tree.path(n)).collect();
            (entries, targets.iter().map(|&n| tree.node(n).size).sum())
        };
        if entries.is_empty() {
            return;
        }
        let exclusions = self.exclusions.as_deref().cloned().unwrap_or_default();
        let form = cx.new(|cx| ArchiveForm::new(entries, total, &exclusions, window, cx));
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let (form_ok, weak) = (form.clone(), weak.clone());
            dialog
                .title("Als Archiv packen")
                .w(px(620.))
                .child(form.clone())
                .footer(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child(Button::new("archive-cancel").label("Abbrechen").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("archive-ok").primary().label("Packen").on_click(move |_, window, cx| {
                            match form_ok.read(cx).spec(cx) {
                                Ok((spec, exclusions)) => {
                                    weak.update(cx, |this, cx| this.start_archive(spec, exclusions, cx)).ok();
                                    window.close_dialog(cx);
                                }
                                Err(err) => form_ok.update(cx, |f, cx| f.set_error(err, cx)),
                            }
                        })),
                )
        });
    }

    fn start_archive(&mut self, spec: ArchiveSpec, exclusions: Exclusions, cx: &mut Context<Self>) {
        let progress = Arc::new(ArchiveProgress::new());
        let output = spec.output.clone();
        let work = cx.background_executor().spawn({
            let progress = progress.clone();
            async move {
                let filter = archive_dialog::exclusion_filter(exclusions);
                platzwart_archive::create(&spec, Some(&*filter), &progress)
            }
        });
        let task = cx.spawn({
            let output = output.clone();
            async move |this, cx| {
                let result = work.await;
                this.update(cx, |this, cx| this.finish_archive(&output, result, cx)).ok();
            }
        });
        self.archive_jobs.push(ArchiveJob { output, progress, _task: task });
        cx.notify();
    }

    fn finish_archive(
        &mut self,
        output: &std::path::Path,
        result: Result<platzwart_archive::Summary, platzwart_archive::ArchiveError>,
        cx: &mut Context<Self>,
    ) {
        self.archive_jobs.retain(|job| job.output != output);
        let name = output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.message = Some(match result {
            Ok(summary) => {
                let mut text = format!(
                    "{name} erstellt: {} Dateien, {} → {}",
                    format::count(summary.files),
                    format::bytes(summary.bytes_in),
                    format::bytes(summary.bytes_out)
                );
                if !summary.skipped.is_empty() {
                    text.push_str(&format!(" · {} übersprungen", summary.skipped.len()));
                }
                text
            }
            Err(platzwart_archive::ArchiveError::Cancelled) => format!("{name}: abgebrochen"),
            Err(err) => format!("{name}: {err}"),
        }
        .into());
        // Show the new archive in its folder.
        let folder = self.tree.as_ref().and_then(|t| output.parent().and_then(|p| t.borrow().find_path(p)));
        if let Some(folder) = folder {
            self.rescan(&[folder], cx);
        }
        cx.notify();
    }

    fn cancel_archives(&mut self, cx: &mut Context<Self>) {
        for job in &self.archive_jobs {
            job.progress.cancel();
        }
        cx.notify();
    }

    fn toggle_flag(&mut self, flag: fn(&mut SearchFlags) -> &mut bool, cx: &mut Context<Self>) {
        let value = flag(&mut self.flags);
        *value = !*value;
        if self.search.is_some() || !self.fields.line.read(cx).value().trim().is_empty() {
            self.run_search(cx);
        }
        cx.notify();
    }

    fn toggle_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_expanded = !self.search_expanded;
        if self.search_expanded {
            // Carry the single line over into the multi-line field.
            let line = self.fields.line.read(cx).value().to_string();
            if self.fields.terms.read(cx).value().trim().is_empty() {
                self.fields.terms.update(cx, |t, cx| t.set_value(line, window, cx));
            }
            window.focus(&self.fields.terms.focus_handle(cx), cx);
        } else {
            let first = self.fields.terms.read(cx).value().lines().next().unwrap_or_default().to_string();
            self.fields.line.update(cx, |t, cx| t.set_value(first, window, cx));
        }
        cx.notify();
    }

    fn toggle_grouping(&mut self, cx: &mut Context<Self>) {
        self.files_table.update(cx, |t, cx| {
            let grouped = !t.delegate().is_grouped();
            t.delegate_mut().set_grouped(grouped);
            t.refresh(cx);
            cx.notify();
        });
    }

    // --- panels ----------------------------------------------------------------

    fn panel_id(&self, kind: PanelKind) -> PanelId {
        match kind {
            PanelKind::Folders => PanelId::from(self.folders.entity_id()),
            PanelKind::Files => PanelId::from(self.files.entity_id()),
            PanelKind::Treemap => PanelId::from(self.treemap.entity_id()),
        }
    }

    fn panel_open(&self, kind: PanelKind, cx: &App) -> bool {
        self.dock.read(cx).panel(self.panel_id(kind)).is_some()
    }

    fn toggle_panel(&mut self, kind: PanelKind, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.panel_open(kind, cx);
        let (folders, files, treemap) = (self.folders.clone(), self.files.clone(), self.treemap.clone());
        self.dock.update(cx, |area, cx| match (kind, open) {
            (PanelKind::Folders, true) => area.remove_panel(folders, window, cx),
            (PanelKind::Files, true) => area.remove_panel(files, window, cx),
            (PanelKind::Treemap, true) => area.remove_panel(treemap, window, cx),
            (PanelKind::Folders, false) => {
                area.add_panel_view(panel_handle(folders), DockPlacement::Left, None, window, cx)
            }
            (PanelKind::Files, false) => area.add_panel_view(panel_handle(files), DockPlacement::Center, None, window, cx),
            (PanelKind::Treemap, false) => {
                area.add_panel_view(panel_handle(treemap), DockPlacement::Right, None, window, cx)
            }
        });
        cx.notify();
    }

    // --- rendering -----------------------------------------------------------

    fn scan_status(&self, tree: &FsTree) -> String {
        let root = tree.node(tree.root());
        let drives = if self.scanned_drives == 1 { "1 Laufwerk".to_string() } else { format!("{} Laufwerke", self.scanned_drives) };
        let totals = format!("{} · {} Dateien · {} Ordner", format::bytes(root.size), format::count(root.files), format::count(root.dirs));
        let mut status = match (&self.main_scan, self.scan_time) {
            (Some(scanner), _) => format!("Scanne {drives} … {totals} · {}", format::seconds(scanner.elapsed())),
            (None, Some(time)) if self.scan_cancelled => format!("Scan abgebrochen nach {} · {totals}", format::seconds(time)),
            (None, Some(time)) => format!("{drives} gescannt in {} · {totals}", format::seconds(time)),
            (None, None) => totals,
        };
        if tree.errors > 0 {
            status.push_str(&format!(" · {} nicht lesbar", format::count(tree.errors)));
        }
        status
    }

    /// Left part of the status bar, like the classic Explorer: item count and
    /// size, or what is selected.
    fn selection_status(&self, tree: &FsTree, cx: &App) -> String {
        let list = self.files_table.read(cx).delegate();
        if list.is_this_pc() {
            return format!("{} Laufwerke", self.drives.len());
        }
        let size_of = |nodes: &mut dyn Iterator<Item = NodeId>| nodes.map(|n| tree.node(n).size).sum::<u64>();
        let selection = list.selection();
        let items = format!("{} Elemente ({})", format::count(list.len() as u64), format::bytes(size_of(&mut list.entries().iter().copied())));
        if selection.is_empty() {
            items
        } else {
            format!(
                "{items} · {} ausgewählt ({})",
                format::count(selection.len() as u64),
                format::bytes(size_of(&mut selection.iter().copied()))
            )
        }
    }

    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let flags = self.flags;
        let grouped = self.files_table.read(cx).delegate().is_grouped();
        let scan_button = if self.main_scan.is_some() {
            Button::new("cancel").label("Abbrechen").on_click(cx.listener(|this, _, _, cx| this.cancel_scan(cx)))
        } else {
            Button::new("rescan").label("Neu scannen").on_click(cx.listener(|this, _, window, cx| this.start_scan(window, cx)))
        };
        let toggle = |id: &'static str, icon: IconName, tooltip: &'static str, on: bool| {
            Button::new(id).small().ghost().icon(Icon::new(icon)).tooltip(tooltip).selected(on)
        };
        let weak = cx.entity().downgrade();
        let panel_states = [
            (PanelKind::Folders, "Ordner", self.panel_open(PanelKind::Folders, cx)),
            (PanelKind::Files, "Dateien", self.panel_open(PanelKind::Files, cx)),
            (PanelKind::Treemap, "Treemap", self.panel_open(PanelKind::Treemap, cx)),
        ];

        h_flex()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .child(Button::new("up").ghost().icon(Icon::new(IconName::ArrowUp)).tooltip("Übergeordneter Ordner").on_click(cx.listener(|this, _, window, cx| this.go_up(window, cx))))
            .child(div().flex_1().min_w(px(200.)).child(Input::new(&self.address)))
            .child(
                h_flex()
                    .gap_0p5()
                    .child(div().w(px(260.)).child(Input::new(&self.fields.line).disabled(self.search_expanded)))
                    .child(toggle("regex", IconName::Regex, "Regulärer Ausdruck", flags.regex).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.regex, cx))))
                    .child(toggle("case", IconName::CaseSensitive, "Groß-/Kleinschreibung beachten", flags.case_sensitive).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.case_sensitive, cx))))
                    .child(toggle("word", IconName::WholeWord, "Nur ganze Wörter", flags.whole_word).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.whole_word, cx))))
                    .child(toggle("contents", IconName::FileText, "Im Dateiinhalt suchen", flags.contents).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.contents, cx))))
                    .child(toggle("flat", IconName::List, "Treffer als flache Liste", flags.flat).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.flat, cx))))
                    .child(
                        toggle(
                            "expand",
                            if self.search_expanded { IconName::ChevronUp } else { IconName::ChevronDown },
                            "Mehrere Suchbegriffe und Ausschlüsse",
                            self.search_expanded || self.exclusions.is_some(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_expanded(window, cx))),
                    ),
            )
            .child(
                Button::new("group")
                    .icon(Icon::new(IconName::CalendarDays))
                    .label("Gruppieren")
                    .tooltip("Nach Aktualität gruppieren (Heute, Gestern, Letzte Woche …)")
                    .selected(grouped)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_grouping(cx))),
            )
            .child(scan_button)
            .child(Button::new("view").label("Ansicht").dropdown_menu(move |menu, _, _| {
                panel_states.iter().fold(menu, |menu, &(kind, label, open)| {
                    let weak = weak.clone();
                    menu.item(PopupMenuItem::new(label).checked(open).on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.toggle_panel(kind, window, cx)).ok();
                    }))
                })
            }))
            .into_any_element()
    }

    fn render_search_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex().gap_1().child(div().text_xs().text_color(theme.muted_foreground).child(label)).child(Input::new(input).small())
        };
        h_flex()
            .items_start()
            .gap_4()
            .p_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(
                v_flex()
                    .flex_1()
                    .gap_1()
                    .child(div().text_xs().text_color(theme.muted_foreground).child("Suchbegriffe – einer pro Zeile, ein Treffer genügt"))
                    .child(Textarea::new(&self.fields.terms)),
            )
            .child(
                v_flex()
                    .w(px(360.))
                    .gap_2()
                    .child(field("Dateiendungen ausschließen", &self.fields.extensions))
                    .child(field("Namen ausschließen (Ordner oder Dateien)", &self.fields.names))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(field("Mindestgröße", &self.fields.min_size)))
                            .child(div().flex_1().child(field("Höchstgröße", &self.fields.max_size))),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .pt_4()
                    .child(Button::new("search-go").primary().label("Suchen").on_click(cx.listener(|this, _, _, cx| this.run_search(cx))))
                    .child(Button::new("search-reset").label("Zurücksetzen").on_click(cx.listener(|this, _, window, cx| this.reset_search(window, cx)))),
            )
            .into_any_element()
    }
}

impl Render for Platzwart {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (selection, scan) = match &self.tree {
            Some(tree) => {
                let tree = tree.borrow();
                (self.selection_status(&tree, cx), self.scan_status(&tree))
            }
            None => (String::new(), String::new()),
        };
        let middle = match (&self.search, &self.message) {
            (Some(active), _) => {
                let progress = active.contents.as_ref().map(|c| c.progress());
                match progress {
                    Some((done, total)) => format!("{} {} / {}", active.summary, format::count(done), format::count(total as u64)),
                    None => active.summary.clone(),
                }
            }
            (None, Some(message)) => message.to_string(),
            (None, None) => String::new(),
        };
        let archive = self.archive_jobs.first().map(|job| job.status());
        let exclusions_note = self.exclusions.as_ref().map(|_| "Ausschlüsse aktiv");

        let toolbar = self.render_toolbar(cx);
        let search_panel = self.search_expanded.then(|| self.render_search_panel(cx));
        let status_bar = h_flex()
            .px_3()
            .py_1()
            .gap_4()
            .border_t_1()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(div().flex_shrink_0().child(selection))
            .children(exclusions_note.map(|note| div().flex_shrink_0().text_color(theme.warning).child(note)))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(middle))
            .children(archive.map(|status| {
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .text_color(theme.foreground)
                    .child(status)
                    .child(
                        Button::new("archive-stop")
                            .xsmall()
                            .label("Abbrechen")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_archives(cx))),
                    )
            }))
            .child(div().flex_shrink_0().child(scan));

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(toolbar)
            .children(search_panel)
            .child(div().flex_1().min_h(px(0.)).child(self.dock.clone()))
            .child(status_bar)
    }
}

/// Comparable form of exclusions, to skip re-filtering when nothing changed.
fn exclusions_key(e: &Exclusions) -> (Vec<String>, Vec<String>, Option<u64>, Option<u64>) {
    (e.extensions.clone(), e.names.clone(), e.min_size, e.max_size)
}
