//! A window of Platzwart: toolbar with address and search, a dock area
//! holding the panels (any number of Files, and those of [`PanelKind`]:
//! Folders, Treemap, Details, Preview, Console), and the status bar.
//!
//! It reads the index of the process (see `crate::index`), which all
//! windows share, through a lens of its own – what its exclusions leave
//! out. The first window's index starts the scan of all drives; every panel
//! shows the partial result and grows with it.
//!
//! Here: [`Platzwart`] with its fields and `new`, the types it keeps, small
//! helpers. Each area of its work is a file of its own with an `impl
//! Platzwart` block: [`file_views`], [`scanning`], [`navigation`],
//! [`history_menu`], [`commands`], [`drop_menu`], [`rename_undo`], [`searching`], [`archive`],
//! [`new_entries`], [`address_bar`], [`settings`], [`keys`], [`docks`], [`layout`],
//! [`panel_kinds`] and [`render`] (with `Render`). The tests are in `tests/`.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, InsertTarget, PaneRef, PanelId, panel_handle};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_archive::{ArchiveSpec, Progress as ArchiveProgress};
use platzwart_core::browse::{self, DriveInfo};
use platzwart_core::network::UncPath;
use platzwart_core::search::{self, ContentSearch, Exclusions, Query, SearchOptions};
use platzwart_core::tree::NO_NODE;
use platzwart_core::{LensId, NodeId, TreeView, format};
use platzwart_shell::{FileOp, OpUi};

use crate::archive_dialog::{self, ArchiveForm};
use crate::jobs::{Job, Steer, Work};
use crate::changes_panel::{ChangesEvent, ChangesPanel};
use crate::details_panel::{DetailsEvent, DetailsPanel};
use crate::dialog_choices::{Choice, Choices, Kind, TextAsk, WithChoices as _, ask_text, valid_name};
use crate::search_bar::{SearchBar, SearchBarEvent, SearchFlags, SearchSnapshot};
use crate::console_panel::{self, ConsoleEvent, ConsolePanel};
use crate::i18n;
use crate::tiles;
use crate::preview_panel::{PreviewEvent, PreviewPanel};
use crate::remote_panel::RemotePanel;
use crate::exclusion_editor::{ExclusionEditor, ExclusionEditorEvent};
use crate::handover::{self, Handover};
use crate::file_list::{FileList, Flat, ListMode};
use crate::files_panel::{FilesEvent, FilesPanel};
use crate::folder_tree::{FolderEvent, FolderTree, Place, Section};
use crate::icons::{IconCache, SharedIcons};
use crate::index::network::{Login, Trouble, Wants};
use crate::index::{ActivityChanged, Index, NewTree};
use crate::model::{Command, CommandHandler, DragEntries, DropHandler, DropTarget, NewKind, SharedTree};
use crate::dock_skin::Skin;
use crate::panels::{self, PanelFrame};
use crate::rename_panel::{RenameEvent, RenamePanel};
use crate::content_memory;
use crate::explorer_menu;
use crate::chip_help;
use crate::search_chips::{Chip, ChipKind, ChipText as _};
use gpui_kit::component::popover::Popover;
use crate::undo;
use crate::own_change::OwnChange;
use crate::shell;
use crate::treemap_view::{TreemapEvent, TreemapView};
use crate::appearance;
use crate::default_explorer;
use crate::layout::Layout;
use crate::lines;
use crate::zoom;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};

mod address_bar;
mod archive;
mod commands;
mod docks;
mod drop_menu;
mod file_views;
mod history_menu;
mod keys;
mod layout;
mod navigation;
mod new_entries;
mod operations;
mod panel_kinds;
mod previews;
mod render;
mod rename_undo;
mod scanning;
mod searching;
mod seeking;
mod settings;
mod updating;
#[cfg(test)]
mod tests;

/// The zoom steps the View menu offers, in percent.
const ZOOM_STEPS: [u32; 9] = [70, 80, 90, 100, 110, 125, 150, 175, 200];
/// How often scan results and search hits are pulled into the views.
const TICK: Duration = Duration::from_millis(150);
const SEARCH_DELAY: Duration = Duration::from_millis(300);
/// How long what an own change brought may take to arrive before what came
/// of it is selected anyway (see `show_change`).
const SELECT_WAIT: Duration = Duration::from_secs(5);

/// Selection size, list size, first selected, first shown, folder, matches:
/// enough to tell whether the rename panel has to take new entries.
type RenameFingerprint = (usize, usize, Option<NodeId>, Option<NodeId>, NodeId, usize);

/// When a list that follows the tree was made (the flat list, a name
/// search's matches), for which tree, and how long it took.
struct Built {
    at: std::time::Instant,
    structure: u64,
    cost: Duration,
}

impl Built {
    /// Made now from the tree as it is (`structure`), in `since.elapsed()`.
    fn since(since: std::time::Instant, structure: u64) -> Self {
        Self { at: std::time::Instant::now(), structure, cost: since.elapsed() }
    }

    /// The tree changed since, and making it anew is due: at most every
    /// second and a half, and never more often than ten times its own cost.
    fn stale(&self, structure: u64) -> bool {
        self.structure != structure && self.at.elapsed() > Duration::from_millis(1500).max(self.cost * 10)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelKind {
    Folders,
    Treemap,
    Details,
    Preview,
    Console,
    Changes,
}

impl PanelKind {
    const ALL: [PanelKind; 6] =
        [PanelKind::Folders, PanelKind::Treemap, PanelKind::Details, PanelKind::Preview, PanelKind::Console, PanelKind::Changes];

    /// The name shown on its tab and in the menus.
    fn label(self) -> &'static str {
        match self {
            PanelKind::Folders => tr!("Folders"),
            PanelKind::Treemap => tr!("Treemap"),
            PanelKind::Details => tr!("Details"),
            PanelKind::Preview => tr!("Preview"),
            PanelKind::Console => tr!("Console"),
            PanelKind::Changes => tr!("Changes"),
        }
    }
}

/// Where a navigation came from, so that view is not updated again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    FolderTree,
    Treemap,
    /// Back or forward: leaves the history as it is.
    History,
    /// A recent folder in the tree: not counted as a visit, so the list
    /// keeps its order.
    Shortcut,
    Other,
}

struct ActiveSearch {
    scope: NodeId,
    hits: Vec<NodeId>,
    contents: Option<ContentSearch>,
    summary: String,
    /// A list from the details panel (files of a type …), not a typed search:
    /// shown as a filter that can be removed.
    from_details: bool,
    /// A search by name (or for the lists alone): what it looks for, and
    /// when its matches were found – they are found again as the tree
    /// changes (a scan, other programs). `None` for a search through
    /// contents and the details panel's lists.
    by_name: Option<seeking::ByName>,
    /// A search through contents whose files are still being found: what
    /// it looks for.
    reading: Option<Query>,
    /// Its matches are shown (not yet while the first are worked out: the
    /// views go on showing what they showed).
    shown: bool,
}

/// What came over from the Platzwart that started this one and waits for
/// the scan (see `Platzwart::take_over`).
struct Arriving {
    /// The other Files panels' folders: list, folder.
    views: Vec<(usize, PathBuf)>,
    back: Vec<Option<PathBuf>>,
    forward: Vec<Option<PathBuf>>,
    /// A search ran, in this folder (`None` inside: "This PC").
    scope: Option<Option<PathBuf>>,
}

/// Whether the buttons that open panels (Treemap, Details, Preview,
/// Console) fit into the command bar. Measured while drawing – the room
/// left over in the bar, their own width – and decided for the next frame:
/// without room they go (the View menu still has the panels), with room
/// for them again they come back.
#[derive(Default)]
struct PanelButtons {
    hidden: Cell<bool>,
    /// Their width when last shown.
    width: Cell<Pixels>,
}

impl PanelButtons {
    /// Less room left over than this: too tight.
    const SLACK: Pixels = px(8.);

    /// The bar has `room` left over: hide or show the buttons? Changes
    /// anything only in a frame with something to change.
    fn fit(&self, room: Pixels) -> bool {
        let hide = if self.hidden.get() { room < self.width.get() + Self::SLACK } else { room < Self::SLACK };
        self.hidden.replace(hide) != hide
    }
}

/// What [Esc] put aside: the search and the filters (see
/// `Platzwart::toggle_filters`) – and what a step of the history was shown
/// with (see [`Visit`]).
#[derive(Clone, Default)]
struct Parked {
    /// What the search field held.
    search: SearchSnapshot,
    exclusions_on: bool,
    /// The search ran in this folder.
    scope: Option<NodeId>,
    /// A list from the details panel: where, its files and what it is.
    details: Option<(NodeId, Vec<NodeId>, String)>,
}

/// A step of the history (back and forward): the folder, and the search
/// and the filters it was shown with – its menu opens it with them again
/// (see [`history_menu`]) –, and where the folder tree showed it (below a
/// Quick access entry, say). Handed over by the Platzwart that started this
/// one, a step comes without them.
#[derive(Clone)]
struct Visit {
    folder: NodeId,
    filters: Rc<Parked>,
    place: Place,
}

impl Visit {
    /// `folder`, with no search and no filters known, in its own place.
    fn plain(folder: NodeId) -> Self {
        Visit { folder, filters: Rc::default(), place: Place::Own }
    }
}

/// One Files panel and its table.
struct FileView {
    panel: Entity<FilesPanel>,
    table: Entity<TableState<FileList>>,
    /// Where the folder tree shows its folder: brought to the front, the
    /// tree shows it there again.
    place: Place,
}

pub struct Platzwart {
    /// The index all windows share, and this window's lens on it.
    index: Entity<Index>,
    lens: LensId,
    /// The index's tree, as this window sees it.
    tree: Option<SharedTree>,
    drives: Vec<DriveInfo>,
    last_version: u64,
    /// The tree's structure version the lists were last rebuilt for.
    last_structure: u64,
    /// How far the search for the network's computers was at the last tick.
    network_search: crate::index::network::Search,

    icons: SharedIcons,
    thumbs: tiles::SharedThumbs,
    tile_slider: Entity<SliderState>,
    on_command: CommandHandler,
    on_drop: DropHandler,

    address: Entity<InputState>,
    /// The search field: what is typed, its chips and options.
    search_bar: Entity<SearchBar>,
    exclusion_editor: Entity<ExclusionEditor>,
    search: Option<ActiveSearch>,
    pending_search: Option<Task<()>>,
    /// The search's long work, on a thread (see `seeking`).
    search_job: Option<seeking::SearchJob>,
    /// Counts the works asked for: an older one's result is dropped.
    search_generation: u64,
    /// What an own change brought (see `show_change`), to select in the
    /// list once it is all in the tree; since when it waits.
    pending_select: Option<(Vec<PathBuf>, std::time::Instant)>,
    /// A folder or file just made with "New", to be named in place.
    fresh: Option<new_entries::Fresh>,
    /// The folder given on the command line (Win+E / "Open folder" when
    /// Platzwart replaces Explorer): opened once the scan reaches it.
    start_path: Option<PathBuf>,
    /// Handed over by the Platzwart that started this one, still to come.
    arriving: Option<Arriving>,
    /// The search and the filters [Esc] put aside, for [Esc] again.
    parked: Option<Parked>,
    /// The remote host panels open.
    remote_panels: Vec<Entity<RemotePanel>>,
    /// Console tabs made panels of their own (see `add_own_console`).
    own_consoles: Vec<(Entity<ConsolePanel>, Subscription)>,
    /// LocalSend (started on request).
    nearby: Entity<crate::nearby::Nearby>,
    /// Locked folders already asked about (this run).
    access_asked: std::collections::HashSet<PathBuf>,
    /// A folder to open on the next frame (where a window is at hand).
    open_soon: Option<NodeId>,
    settings_open: bool,
    /// When a click outside closed the settings card.
    settings_closed_at: Option<std::time::Instant>,
    /// Memory for file contents between content searches (a step of [`content_memory::STEPS_MB`]).
    cache_slider: Entity<SliderState>,
    /// How much of a file the preview reads (a step of [`crate::preview_limit::STEPS_MB`]).
    preview_slider: Entity<SliderState>,
    /// What Explorer's menu was last read ahead for: selection and folder shown.
    explorer_prepared: Option<(Vec<NodeId>, NodeId)>,
    /// The last finished content search: files from memory, files searched.
    last_content_search: Option<(u64, u64)>,

    dock: Entity<DockArea>,
    folders: Entity<FolderTree>,
    treemap: Entity<TreemapView>,
    details: Entity<DetailsPanel>,
    /// The file chosen in the Changes panel, with the list's selection then:
    /// in the preview and the details until that selection changes.
    changes_chosen: Option<(PathBuf, Vec<NodeId>)>,
    preview: Entity<PreviewPanel>,
    /// The previews opened beside the first (see `previews`).
    more_previews: Vec<Entity<PreviewPanel>>,
    /// Counts the clicks into previews (their `focused_at`).
    preview_clock: u64,
    console: Entity<ConsolePanel>,
    /// The files changed since it opened (see `changes_panel`).
    changes: Entity<ChangesPanel>,
    views: Vec<FileView>,
    /// The file view navigation, status bar, treemap and details follow.
    active: usize,

    /// The folder the active file view shows.
    current: NodeId,
    /// Where the folder tree shows it: a folder opened inside the Quick
    /// access entry (or subst drive) it is shown below is shown there too.
    place: Place,
    /// "Flat": the list shows all files below the folder (while searching:
    /// the matches below it) instead of the folder's contents.
    flat: bool,
    /// When the flat list was last put together (it follows a growing tree,
    /// but not on every tick).
    flat_built: Option<Built>,
    /// "Flat" was switched on by a search (and goes off with it).
    flat_by_search: bool,
    /// Folders shown before (back) and after going back (forward), like
    /// Explorer – each with the search and the filters it was shown with.
    back: Vec<Visit>,
    forward: Vec<Visit>,
    /// The menu of Back or Forward, while it is open (see [`history_menu`]).
    history_menu: Option<history_menu::Open>,
    /// Back or Forward held down: held long enough, its menu opens.
    history_press: history_menu::Press,
    /// Where Back and Forward were drawn: their menus open below them.
    history_buttons: Rc<history_menu::Buttons>,
    /// The menu of a drop with the right mouse button, while it is open
    /// (see [`drop_menu`]).
    drop_menu: Option<drop_menu::Open>,
    message: Option<SharedString>,
    /// Entries hidden from every view and left out of all sizes.
    exclusions: Option<Rc<Exclusions>>,
    /// The operations running in the background, the oldest first (see
    /// [`crate::jobs`]); `next_job` numbers them.
    jobs: Vec<Job>,
    next_job: u64,
    /// File operations that can be undone (Ctrl+Z).
    history: undo::History,
    /// The panel buttons in the command bar, shown while there is room.
    panel_buttons: Rc<PanelButtons>,
    /// Copied or cut while something was hidden: what of it was shown,
    /// which is what a paste takes along.
    clip: Option<crate::clip_plan::Clip>,
    /// The field in the command bar telling what is on the clipboard, and
    /// its card.
    clipboard: Entity<crate::clipboard_view::ClipboardView>,
    /// Bulk renaming; docked at the bottom while in use.
    rename: Entity<RenamePanel>,
    /// What the rename panel last took (see `rename_fingerprint`).
    rename_sync: Option<RenameFingerprint>,
    /// What the exclusions leave out as last asked for (`exclusions`: as
    /// worked out, see `count_exclusions`), and the thread working it out.
    leaving: seeking::Leaving,
    exclusions_job: Option<seeking::ExclusionsJob>,
    /// The layout as last written to disk, to write only changes.
    layout_saved: String,
    /// A layout not written yet, and since when it is as it is (written
    /// once it stays so for a moment).
    layout_changed: Option<(Layout, std::time::Instant)>,
    /// The layout last given to a thread to write (written once more as
    /// the window closes, in case the thread did not get to it).
    layout_sent: Option<Layout>,
    _ticker: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Platzwart {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The pictures of the programs added to the context menu.
        crate::menu_custom::load_pictures(cx);
        let address =cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Path")));
        let search_bar = cx.new(|cx| SearchBar::new(window, cx));
        let exclusion_editor = cx.new(|cx| ExclusionEditor::remembered(window, cx));
        exclusion_editor.update(cx, |e, _| e.set_offers_reset(true));
        let initial_exclusions = {
            let e = exclusion_editor.read(cx).exclusions().clone();
            (!e.is_empty()).then(|| Rc::new(e))
        };

        let tile_slider = cx.new(|_| {
            // The share of the list's width a tile takes, in percent.
            SliderState::new().min(tiles::MIN_SHARE).max(tiles::MAX_SHARE).step(1.).default_value(tiles::view().share)
        });
        let cache_step = content_memory::step_of(content_memory::size_mb(cx)) as f32;
        let preview_step = crate::preview_limit::step_of(crate::preview_limit::mb(cx)) as f32;
        let preview_slider = cx.new(|_| {
            SliderState::new().min(0.).max((crate::preview_limit::STEPS_MB.len() - 1) as f32).step(1.).default_value(preview_step)
        });
        let cache_slider = cx.new(|_| {
            SliderState::new().min(0.).max((content_memory::STEPS_MB.len() - 1) as f32).step(1.).default_value(cache_step)
        });
        let folders = cx.new(FolderTree::new);
        let nearby = crate::nearby::Nearby::shared(cx);
        folders.update(cx, |f, cx| f.set_nearby(nearby.clone(), cx));
        let treemap = cx.new(TreemapView::new);
        let details = cx.new(DetailsPanel::new);
        let preview = cx.new(PreviewPanel::new);
        let console = cx.new(ConsolePanel::new);
        // What changes on disk, counted by the index: filtered as the
        // options say; the panel counts file by file while open.
        let activity = Index::shared(cx).read(cx).activity().clone();
        crate::changes::init(activity.clone(), cx);
        let changes = cx.new(|cx| ChangesPanel::new(activity, window, cx));
        let app = cx.entity().downgrade();
        console.update(cx, |console, _| {
            console.set_folder_source(Rc::new(move |cx| app.upgrade().and_then(|app| app.read(cx).current_folder_path())));
        });

        // Context menus, shortcuts and drops in the panels call back into the app.
        let weak = cx.entity().downgrade();
        let on_command: CommandHandler = Rc::new({
            let weak = weak.clone();
            move |command, node, window, cx| {
                weak.update(cx, |this, cx| this.run_command(command, node, window, cx)).ok();
            }
        });
        let on_drop: DropHandler = Rc::new({
            let weak = weak.clone();
            move |target, paths, window, cx| {
                weak.update(cx, |this, cx| this.dropped(target, paths, window, cx)).ok();
            }
        });
        let icons = IconCache::shared();
        folders.update(cx, |f, _| {
            f.set_handlers(on_command.clone(), on_drop.clone());
            f.set_icons(icons.clone());
        });

        let dock = cx.new(|cx| {
            let skin = DockSkin::new(cx);
            DockArea::new("platzwart", Some(1), window, cx).with_renderer(Skin::new(skin))
        });
        let frame = |kind: PanelKind| PanelFrame {
            title: kind.label(),
            roams: true,
            on_close: Rc::new({
                let weak = weak.clone();
                move |window, cx| {
                    weak.update(cx, |this, cx| this.set_panel_open(kind, false, window, cx)).ok();
                }
            }),
        };
        panels::register(folders.entity_id(), frame(PanelKind::Folders));
        panels::register(treemap.entity_id(), frame(PanelKind::Treemap));
        panels::register(details.entity_id(), frame(PanelKind::Details));
        panels::register(preview.entity_id(), frame(PanelKind::Preview));
        panels::register(console.entity_id(), frame(PanelKind::Console));
        panels::register(changes.entity_id(), frame(PanelKind::Changes));
        let rename = cx.new(|cx| RenamePanel::new(window, cx));
        // Tests never read the real clipboard.
        let clipboard = cx.new(|cx| crate::clipboard_view::ClipboardView::new(platzwart_shell::clipboard_data, !cfg!(test), cx));
        panels::register(
            rename.entity_id(),
            PanelFrame {
                title: tr!("Rename"),
                roams: true,
                on_close: Rc::new({
                    let weak = weak.clone();
                    move |window, cx| {
                        weak.update(cx, |this, cx| this.close_rename_panel(window, cx)).ok();
                    }
                }),
            },
        );
        dock.update(cx, |area, cx| {
            area.set_center(DockLayout::tabs(), window, cx);
            area.set_dock(DockPlacement::Left, DockLayout::tabs().panel_view(panel_handle(folders.clone()), cx), window, cx);
            area.set_dock(
                DockPlacement::Right,
                // Details on top, the treemap below it.
                DockLayout::v_split()
                    .child(DockLayout::tabs().panel_view(panel_handle(details.clone()), cx), Some(px(320.)))
                    .child(DockLayout::tabs().panel_view(panel_handle(treemap.clone()), cx), None),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Left, px(340.), window, cx);
            area.set_dock_size(DockPlacement::Right, px(440.), window, cx);
        });

        let mut subscriptions = vec![
            crate::model::cancel_drags_on_escape(cx),
            cx.observe(&clipboard, |_, _, cx| cx.notify()),
            cx.subscribe(&rename, |this, _, RenameEvent::Applied(applied), cx| this.renamed(applied.clone(), cx)),
            cx.observe_window_appearance(window, |_, window, cx| appearance::system_changed(window, cx)),
            cx.subscribe_in(&console, window, |this, from, event: &ConsoleEvent, window, cx| this.on_console_event(from, event, window, cx)),
            cx.subscribe_in(&preview, window, Self::on_preview_event),
            cx.subscribe_in(&details, window, |this, _, event: &DetailsEvent, window, cx| match event {
                DetailsEvent::Reveal(node) => {
                    if let Some(parent) = this.parent_of(*node) {
                        this.open_folder(parent, Origin::Other, window, cx);
                        this.select_in_list(*node, cx);
                    }
                }
                DetailsEvent::ShowFiles { title, nodes } => this.show_files(title, nodes.clone(), window, cx),
                DetailsEvent::Fullscreen => this.preview_fullscreen(window, cx),
            }),
            cx.subscribe_in(&changes, window, |this, _, event: &ChangesEvent, window, cx| match event {
                ChangesEvent::ShowFile(path) => this.show_file(path, window, cx),
                ChangesEvent::Chosen(path) => this.choose_changed(path.clone(), cx),
            }),
            cx.subscribe_in(&folders, window, |this, _, event: &FolderEvent, window, cx| {
                match event {
                    FolderEvent::Selected(node) => this.open_folder(*node, Origin::FolderTree, window, cx),
                    FolderEvent::Shortcut(node) => this.open_folder(*node, Origin::Shortcut, window, cx),
                    FolderEvent::Host(name) => this.open_remote(name, window, cx),
                    FolderEvent::ManageHosts(select) => this.manage_hosts(select.as_deref(), false, window, cx),
                    FolderEvent::NewHost => this.manage_hosts(None, true, window, cx),
                    FolderEvent::StartNearby => this.nearby.update(cx, |n, cx| n.start(cx)),
                    FolderEvent::SendTo { device, paths } => this.send_nearby(device.clone(), paths.clone(), window.window_handle(), cx),
                    FolderEvent::Unfolded(node) => {
                        if let Some(tree) = this.tree.clone() {
                            this.index.update(cx, |index, _| index.open(&tree, *node));
                        }
                    }
                    FolderEvent::ShowFile(path) => this.show_file(path, window, cx),
                    FolderEvent::ChangesPanel(open) => this.set_panel_open(PanelKind::Changes, *open, window, cx),
                    FolderEvent::OwnFilter(on) => this.own_change_filter(*on, window, cx),
                    FolderEvent::Exclude { path, folder } => this.changes.update(cx, |panel, cx| panel.exclude(path, *folder, cx)),
                }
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
            cx.subscribe_in(&search_bar, window, |this, _, event: &SearchBarEvent, window, cx| match event {
                SearchBarEvent::Changed { now: true } => this.refresh_filters(cx),
                SearchBarEvent::Changed { now: false } => this.schedule_search(window, cx),
            }),
            cx.subscribe_in(&exclusion_editor, window, |this, _, event: &ExclusionEditorEvent, window, cx| match event {
                ExclusionEditorEvent::Changed => this.exclusions_changed(cx),
                ExclusionEditorEvent::Reset => this.reset_search(window, cx),
            }),
            // LocalSend is shared by all windows: what concerns none in
            // particular is for the one in front only; what a send brings, for
            // the window that sent.
            cx.subscribe_in(&nearby, window, |this, _, event: &crate::nearby::NearbyEvent, window, cx| {
                let here = window.window_handle();
                let in_front = crate::app_window::front(cx) == Some(here);
                match event {
                    crate::nearby::NearbyEvent::Offer(offer) if in_front => this.ask_offer(offer.clone(), window, cx),
                    crate::nearby::NearbyEvent::Message { text, to } if to.map_or(in_front, |to| to == here) => {
                        this.message = Some(text.clone().into());
                        cx.notify();
                    }
                    crate::nearby::NearbyEvent::Received(folder) if in_front => {
                        this.show_change(OwnChange { dirs: vec![folder.clone()], ..OwnChange::default() }, cx);
                    }
                    _ => {}
                }
            }),
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    crate::app_window::activated(window.window_handle(), cx);
                }
            }),
            cx.subscribe(&tile_slider, |this, _, event: &SliderEvent, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                if let SliderValue::Single(share) = value
                    && (*share - tiles::view().share).abs() >= 0.5
                {
                    tiles::set_view(tiles::View { share: *share });
                    this.refresh_views(cx);
                }
            }),
            cx.subscribe(&preview_slider, |_, _, event: &SliderEvent, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                if let SliderValue::Single(step) = value
                    && let Some(&mb) = crate::preview_limit::STEPS_MB.get(step.round() as usize)
                    && mb != crate::preview_limit::mb(cx)
                {
                    crate::preview_limit::set_mb(mb, cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&cache_slider, |_, _, event: &SliderEvent, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                if let SliderValue::Single(step) = value
                    && let Some(&mb) = content_memory::STEPS_MB.get(step.round() as usize)
                    && mb != content_memory::size_mb(cx)
                {
                    content_memory::set_size_mb(mb, cx);
                    cx.notify();
                }
            }),
        ];
        subscriptions.push(cx.subscribe_in(&dock, window, |this, _, event: &DockEvent, window, cx| {
            if let DockEvent::LayoutChanged = event {
                this.tidy_docks(window, cx);
            }
        }));

        let ticker = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let ticked = this.update_in(cx, |this, window, cx| {
                    this.tick(cx);
                    this.name_fresh(window, cx);
                });
                if ticked.is_err() {
                    break;
                }
            }
        });

        let index = Index::shared(cx);
        let lens = index.update(cx, |index, _| index.new_lens());
        subscriptions.push(cx.subscribe_in(&index, window, |this, _, _: &NewTree, window, cx| this.adopt_tree(window, cx)));
        subscriptions.push(cx.subscribe_in(&index, window, |this, _, trouble: &Trouble, window, cx| this.network_trouble(trouble, window, cx)));
        subscriptions.push(cx.subscribe(&index, |this, _, logged_in: &crate::index::LoggedIn, cx| this.logged_in(&logged_in.0, cx)));
        subscriptions.push(cx.subscribe(&index, |this, _, _: &ActivityChanged, cx| this.activity_changed(cx)));
        // Closing the window: text edited in a preview saved or given up first.
        window.on_window_should_close(cx, {
            let weak = weak.clone();
            move |window, cx| weak.upgrade().is_none_or(|this| this.update(cx, |this, cx| this.all_saved(window, cx)))
        });
        // Quitting: what the layout became is written.
        subscriptions.push(cx.on_app_quit(|this: &mut Self, _| {
            this.flush_layout();
            async {}
        }));
        // A window gone: so is its lens. What its layout became is written.
        subscriptions.push(cx.on_release(|this: &mut Self, cx| {
            this.flush_layout();
            let lens = this.lens;
            this.index.downgrade().update(cx, |index, _| index.release(lens)).ok();
        }));

        let mut app = Self {
            index,
            lens,
            tree: None,
            drives: Vec::new(),
            last_version: 0,
            last_structure: 0,
            network_search: crate::index::network::Search::NotYet,
            icons,
            thumbs: tiles::ThumbCache::shared(),
            tile_slider,
            on_command,
            on_drop,
            address,
            search_bar,
            exclusion_editor,
            search: None,
            pending_search: None,
            search_job: None,
            search_generation: 0,
            dock,
            folders,
            treemap,
            details,
            changes_chosen: None,
            preview,
            more_previews: Vec::new(),
            preview_clock: 0,
            console,
            changes,
            views: Vec::new(),
            active: 0,
            current: 0,
            place: Place::Own,
            flat: false,
            flat_built: None,
            flat_by_search: false,
            back: Vec::new(),
            forward: Vec::new(),
            history_menu: None,
            history_press: Default::default(),
            history_buttons: Rc::default(),
            drop_menu: None,
            message: None,
            exclusions: initial_exclusions,
            pending_select: None,
            fresh: None,
            start_path: None,
            arriving: None,
            parked: None,
            remote_panels: Vec::new(),
            own_consoles: Vec::new(),
            nearby,
            access_asked: std::collections::HashSet::new(),
            open_soon: None,
            settings_open: false,
            settings_closed_at: None,
            cache_slider,
            preview_slider,
            last_content_search: None,
            explorer_prepared: None,
            jobs: Vec::new(),
            next_job: 0,
            history: undo::History::default(),
            panel_buttons: Rc::default(),
            clip: None,
            clipboard,
            rename: rename.clone(),
            rename_sync: None,
            layout_saved: String::new(),
            layout_changed: None,
            layout_sent: None,
            leaving: Default::default(),
            exclusions_job: None,
            _ticker: ticker,
            _subscriptions: subscriptions,
        };
        app.adopt_tree(window, cx);
        app.new_view(window, cx);
        app.restore_layout(window, cx);
        window.focus(&app.folders.focus_handle(cx), cx);
        app
    }
}

/// What the window says while it looks for `path` in the network.
fn looking_for(path: &std::path::Path) -> SharedString {
    tr!("Looking for “{path}” …", path = path.display()).into()
}

/// What the window says while it logs in to `place` in the network.
fn logging_in(place: &str) -> SharedString {
    tr!("Logging in to “{place}” …", place = place).into()
}

/// Whether `path` lies in the network: a UNC path, on a network drive, or
/// (Linux) where GVfs mounts shares. It may not answer for long: no
/// watching, no checks on this thread.
fn in_network(path: &std::path::Path, drives: &[DriveInfo]) -> bool {
    UncPath::parse(&path.to_string_lossy()).is_some()
        || drives.iter().any(|d| d.kind == browse::DriveKind::Network && path.starts_with(&d.root))
        || browse::gvfs_dir().is_some_and(|gvfs| path.starts_with(gvfs))
}

/// The look the address and the search field share, like Explorer: filled
/// while idle, outlined while typing.
fn field_frame(focused: bool, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .h_8()
        .rounded(theme.radius)
        .border_1()
        .when(focused, |this| this.bg(theme.background).border_color(theme.ring))
        .when(!focused, |this| this.bg(theme.secondary).border_color(transparent_black()))
}

/// The arrow after a crumb: a menu of the folders in it, like Explorer.
fn subfolder_chevron(node: NodeId, tree: SharedTree, app: WeakEntity<Platzwart>) -> AnyElement {
    div()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            Button::new(("crumb-more", node as usize))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::ChevronRight))
                .dropdown_menu(move |menu, _, _| {
                    let folders: Vec<(NodeId, String)> = {
                        let tree = tree.borrow();
                        let mut dirs: Vec<_> = tree
                            .live_children(node)
                            .filter(|&c| tree.node(c).is_dir())
                            .map(|c| (c, tree.display_name(c).to_string()))
                            .collect();
                        if node != tree.root() {
                            dirs.sort_by_cached_key(|(_, name)| name.to_lowercase());
                        }
                        dirs
                    };
                    if folders.is_empty() {
                        return menu.item(PopupMenuItem::new(tr!("No subfolders")).disabled(true));
                    }
                    folders.into_iter().fold(menu.scrollable(true).max_h(px(480.)), |menu, (child, name)| {
                        let app = app.clone();
                        menu.item(PopupMenuItem::new(name).on_click(move |_, window, cx| {
                            app.update(cx, |this, cx| this.open_folder(child, Origin::Other, window, cx)).ok();
                        }))
                    })
                }),
        )
        .into_any_element()
}



/// Hands `paths` to Windows' drag and drop until they are dropped – on
/// Linux (X11) to the shell's drag on a thread of its own, which follows
/// the pointer by itself (in tests only noted down, see `DRAGGED_OUT`).
fn system_drag(paths: &[PathBuf], window: isize) {
    // What fails, the drag simply doesn't start: nothing to undo.
    #[cfg(all(not(test), not(target_os = "linux")))]
    let _ = platzwart_shell::drag_out(paths, window);
    #[cfg(all(not(test), target_os = "linux"))]
    {
        let paths = paths.to_vec();
        let _ = std::thread::Builder::new().name("drag-out".into()).spawn(move || platzwart_shell::drag_out(&paths, window));
    }
    #[cfg(test)]
    {
        let _ = window;
        DRAGGED_OUT.with_borrow_mut(|dragged| dragged.push(paths.to_vec()));
    }
}

#[cfg(test)]
thread_local! {
    /// What tests dragged out of the window, drag by drag.
    static DRAGGED_OUT: std::cell::RefCell<Vec<Vec<PathBuf>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether opening `node` leaves the folder `scope`: it is neither that
/// folder nor inside it (a parent, a sibling, another drive).
fn leaves(tree: &TreeView, scope: NodeId, node: NodeId) -> bool {
    !tree.ancestors_and_self(node).any(|a| a == scope)
}

