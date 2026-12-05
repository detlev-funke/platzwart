//! A window of Platzwart: toolbar with address and search, a dock area
//! holding the panels (any number of Files, and those of [`PanelKind`]:
//! Folders, Treemap, Details, Preview, Console), and the status bar.
//!
//! It reads the index of the process (see `crate::index`), which all
//! windows share, through a lens of its own – what its exclusions leave
//! out. The first window's index starts the scan of all drives; every panel
//! shows the partial result and grows with it.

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
use platzwart_core::watch::{Change, Watcher};
use platzwart_core::{LensId, NodeId, TreeView, format};
use platzwart_shell::{FileOp, OpUi};

use crate::archive_dialog::{self, ArchiveForm, ArchiveJob};
use crate::details_panel::{DetailsEvent, DetailsPanel};
use crate::dialog_choices::{Choice, Choices, Kind, WithChoices as _};
use crate::search_terms::{SearchTerms, SearchTermsEvent};
use crate::console_panel::{self, ConsoleEvent, ConsolePanel};
use crate::i18n;
use crate::tiles;
use crate::preview_panel::{PreviewEvent, PreviewPanel};
use crate::remote_panel::RemotePanel;
use crate::exclusion_editor::{ExclusionEditor, ExclusionEditorEvent};
use crate::handover::{self, Handover};
use crate::file_list::{FileList, ListMode};
use crate::files_panel::{FilesEvent, FilesPanel};
use crate::folder_tree::{FolderEvent, FolderTree, Section};
use crate::icons::{IconCache, SharedIcons};
use crate::index::network::Trouble;
use crate::index::{Index, NewTree};
use crate::model::{Command, CommandHandler, DragEntries, DropHandler, DropTarget, NewKind, SharedTree};
use crate::dock_skin::Skin;
use crate::panels::{self, PanelFrame};
use crate::rename_panel::{RenameEvent, RenamePanel};
use crate::content_memory;
use crate::explorer_menu;
use crate::chip_help::{self, ChipHelp, ChipHelpEvent};
use crate::search_chips::{self, Chip, ChipKind};
use gpui_kit::component::popover::Popover;
use crate::undo;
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

/// The zoom steps the View menu offers, in percent.
const ZOOM_STEPS: [u32; 9] = [70, 80, 90, 100, 110, 125, 150, 175, 200];
/// How often scan results and search hits are pulled into the views.
const TICK: Duration = Duration::from_millis(150);
const SEARCH_DELAY: Duration = Duration::from_millis(300);
/// Changes from the watcher handled per tick; more wait for the next one.
const MAX_CHANGES_PER_TICK: usize = 2_000;

/// Selection size, list size, first selected, first shown, folder, matches:
/// enough to tell whether the rename panel has to take new entries.
type RenameFingerprint = (usize, usize, Option<NodeId>, Option<NodeId>, NodeId, usize);

/// When the flat list was built, for which tree, and how long it took.
struct FlatBuilt {
    at: std::time::Instant,
    structure: u64,
    cost: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelKind {
    Folders,
    Treemap,
    Details,
    Preview,
    Console,
}

impl PanelKind {
    const ALL: [PanelKind; 5] =
        [PanelKind::Folders, PanelKind::Treemap, PanelKind::Details, PanelKind::Preview, PanelKind::Console];

    /// The name shown on its tab and in the menus.
    fn label(self) -> &'static str {
        match self {
            PanelKind::Folders => tr!("Folders"),
            PanelKind::Treemap => tr!("Treemap"),
            PanelKind::Details => tr!("Details"),
            PanelKind::Preview => tr!("Preview"),
            PanelKind::Console => tr!("Console"),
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
    /// A frequent or recent folder in the tree: not counted as a visit, so
    /// those lists keep their order.
    Shortcut,
    Other,
}

#[derive(Clone, Copy, Default)]
struct SearchFlags {
    regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    contents: bool,
}

struct ActiveSearch {
    scope: NodeId,
    hits: Vec<NodeId>,
    contents: Option<ContentSearch>,
    summary: String,
    /// A list from the details panel (files of a type …), not a typed search:
    /// shown as a filter that can be removed.
    from_details: bool,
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
/// `Platzwart::toggle_filters`).
struct Parked {
    line: String,
    terms: Vec<(String, bool)>,
    typed: String,
    chips: Vec<Chip>,
    exclusions_on: bool,
    /// The search ran in this folder.
    scope: Option<NodeId>,
    /// A list from the details panel: where, its files and what it is.
    details: Option<(NodeId, Vec<NodeId>, String)>,
}

/// One Files panel and its table.
struct FileView {
    panel: Entity<FilesPanel>,
    table: Entity<TableState<FileList>>,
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
    search_line: Entity<InputState>,
    /// The search terms of the expanded search.
    search_terms: Entity<SearchTerms>,
    exclusion_editor: Entity<ExclusionEditor>,
    flags: SearchFlags,
    search_expanded: bool,
    /// Chips in the search field: extensions, folders, type groups.
    search_chips: Vec<Chip>,
    /// The typing help below the search field.
    search_help: Entity<ChipHelp>,
    search: Option<ActiveSearch>,
    pending_search: Option<Task<()>>,
    /// A freshly created entry to select once the rescan has listed it.
    pending_select: Option<PathBuf>,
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
    preview: Entity<PreviewPanel>,
    console: Entity<ConsolePanel>,
    views: Vec<FileView>,
    /// The file view navigation, status bar, treemap and details follow.
    active: usize,

    /// The folder the active file view shows.
    current: NodeId,
    /// "Flat": the list shows all files below the folder (while searching:
    /// the matches below it) instead of the folder's contents.
    flat: bool,
    /// When the flat list was last put together (it follows a growing tree,
    /// but not on every tick).
    flat_built: Option<FlatBuilt>,
    /// "Flat" was switched on by a search (and goes off with it).
    flat_by_search: bool,
    /// Folders shown before (back) and after going back (forward), like Explorer.
    back: Vec<NodeId>,
    forward: Vec<NodeId>,
    message: Option<SharedString>,
    /// Entries hidden from every view and left out of all sizes.
    exclusions: Option<Rc<Exclusions>>,
    archive_jobs: Vec<ArchiveJob>,
    /// Notices changes made outside the app in the folders shown.
    watcher: Option<Watcher>,
    /// Folders to read again once things have calmed down there.
    refresh_due: std::collections::HashMap<PathBuf, std::time::Instant>,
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
    /// When exclusions were last applied and how long that took, and the
    /// update waiting to come (see `exclusions_changed`).
    exclusions_cost: Option<(std::time::Instant, Duration)>,
    exclusions_pending: Option<Task<()>>,
    /// The layout as last written to disk, to write only changes.
    layout_saved: String,
    _ticker: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Platzwart {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The pictures of the programs added to the context menu.
        crate::menu_custom::load_pictures(cx);
        let address =cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Path")));
        let search_line = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Search (* and ? allowed)")));
        let search_help = cx.new(|cx| ChipHelp::new(&search_line, chip_help::Field::Search, 440., window, cx));
        let search_terms = cx.new(|cx| SearchTerms::new(window, cx));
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
            // Full screen: the arrows go through the list; leaving it, the keys go back to it.
            cx.subscribe_in(&console, window, |this, from, event: &ConsoleEvent, window, cx| this.on_console_event(from, event, window, cx)),
            cx.subscribe_in(&preview, window, |this, _, event: &PreviewEvent, window, cx| match event {
                PreviewEvent::Step(delta) => {
                    if let Some(view) = this.views.get(this.active) {
                        view.panel.update(cx, |p, cx| p.step_to_file(*delta, cx));
                    }
                }
                PreviewEvent::Left => {
                    if let Some(table) = this.table().cloned() {
                        window.focus(&table.focus_handle(cx), cx);
                    }
                    cx.notify();
                }
                // Full screen: the app shows nothing but the preview (see `render`).
                PreviewEvent::Entered => cx.notify(),
                PreviewEvent::Marked(error) => this.marks_changed(error.clone(), cx),
            }),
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
            cx.subscribe_in(&search_line, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.take_chips(false, window, cx);
                    this.schedule_search(window, cx);
                }
                InputEvent::PressEnter { .. } => {
                    this.take_chips(true, window, cx);
                    this.run_search(cx);
                }
                _ => {}
            }),
            cx.subscribe_in(&search_terms, window, |this, _, event: &SearchTermsEvent, window, cx| match event {
                SearchTermsEvent::Changed { now: true } => this.run_search(cx),
                SearchTermsEvent::Changed { now: false } => this.schedule_search(window, cx),
                // `@code`, `*.pdf` and `folder/` there are the search field's chips.
                SearchTermsEvent::Chip(kind) => this.add_chip(kind.clone(), cx),
                SearchTermsEvent::ToggleChip(ix) => this.toggle_chip(*ix, cx),
                SearchTermsEvent::RemoveChip(ix) => this.remove_chip(*ix, cx),
            }),
            cx.subscribe_in(&exclusion_editor, window, |this, _, event: &ExclusionEditorEvent, window, cx| match event {
                ExclusionEditorEvent::Changed => this.exclusions_changed(cx),
                ExclusionEditorEvent::Reset => this.reset_search(window, cx),
            }),
            // A suggestion taken below the search field becomes a chip.
            cx.subscribe(&search_help, |this, _, event: &ChipHelpEvent, cx| {
                let ChipHelpEvent::Pick(pick) = event;
                if let Some(kind) = ChipKind::parse(&pick.typed) {
                    this.add_chip(kind, cx);
                }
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
                        let node = this.tree.as_ref().and_then(|t| t.whole().find_path(folder));
                        if let Some(node) = node {
                            this.rescan(&[node], cx);
                        }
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

        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        });

        let index = Index::shared(cx);
        let lens = index.update(cx, |index, _| index.new_lens());
        subscriptions.push(cx.subscribe_in(&index, window, |this, _, _: &NewTree, window, cx| this.adopt_tree(window, cx)));
        subscriptions.push(cx.subscribe(&index, |this, _, trouble: &Trouble, cx| this.network_trouble(trouble, cx)));
        // A window gone: so is its lens.
        subscriptions.push(cx.on_release(|this: &mut Self, cx| {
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
            search_line,
            search_terms,
            exclusion_editor,
            flags: SearchFlags::default(),
            search_expanded: false,
            search_chips: Vec::new(),
            search_help,
            search: None,
            pending_search: None,
            dock,
            folders,
            treemap,
            details,
            preview,
            console,
            views: Vec::new(),
            active: 0,
            current: 0,
            flat: false,
            flat_built: None,
            flat_by_search: false,
            back: Vec::new(),
            forward: Vec::new(),
            message: None,
            exclusions: initial_exclusions,
            pending_select: None,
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
            archive_jobs: Vec::new(),
            watcher: Watcher::new(),
            refresh_due: std::collections::HashMap::new(),
            history: undo::History::default(),
            panel_buttons: Rc::default(),
            clip: None,
            clipboard,
            rename: rename.clone(),
            rename_sync: None,
            layout_saved: String::new(),
            exclusions_cost: None,
            exclusions_pending: None,
            _ticker: ticker,
            _subscriptions: subscriptions,
        };
        app.adopt_tree(window, cx);
        app.new_view(window, cx);
        app.restore_layout(window, cx);
        window.focus(&app.folders.focus_handle(cx), cx);
        app
    }

    // --- file views -------------------------------------------------------------

    fn view(&self) -> Option<&FileView> {
        self.views.get(self.active)
    }

    fn table(&self) -> Option<&Entity<TableState<FileList>>> {
        self.view().map(|v| &v.table)
    }

    /// Open another Files panel next to the others; it becomes active.
    fn new_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
        let panel = cx.new(|cx| FilesPanel::new(table.clone(), cx));
        let weak = cx.entity().downgrade();
        let panel_id = panel.entity_id();
        table.update(cx, |t, _| {
            let list = t.delegate_mut();
            list.set_handlers(self.on_command.clone(), self.on_drop.clone());
            let weak = weak.clone();
            list.set_rename_handler(Rc::new(move |node, name, window, cx| {
                weak.update(cx, |this, cx| this.finish_rename(node, &name, window, cx)).ok();
            }));
            list.set_icons(self.icons.clone());
        });
        panel.update(cx, |p, _| {
            p.set_thumbs(self.thumbs.clone());
            p.set_command_handler(self.on_command.clone());
            p.set_drop_handler(self.on_drop.clone());
        });
        panels::register(
            panel_id,
            PanelFrame {
                title: tr!("Files"),
                roams: false,
                on_close: Rc::new(move |window, cx| {
                    weak.update(cx, |this, cx| this.close_view(panel_id, window, cx)).ok();
                }),
            },
        );
        if let Some(tree) = self.tree.clone() {
            let drives = self.drives.clone();
            table.update(cx, |t, cx| {
                t.delegate_mut().set_tree(tree.clone());
                t.refresh(cx);
            });
            panel.update(cx, |p, cx| p.set_tree(tree, drives, cx));
        }
        self._subscriptions.push(cx.subscribe_in(&panel, window, move |this, panel, event: &FilesEvent, window, cx| {
            if let Some(ix) = this.views.iter().position(|v| &v.panel == panel) {
                this.activate_view(ix, cx);
            }
            match event {
                FilesEvent::Fullscreen => this.preview_fullscreen(window, cx),
                FilesEvent::Marked(error) => this.marks_changed(error.clone(), cx),
                FilesEvent::Activated => {}
            }
        }));
        self._subscriptions.push(cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
            if let TableEvent::ColumnWidthsChanged(widths) = event {
                table.update(cx, |t, _| t.delegate_mut().remember_widths(widths));
            }
        }));
        self._subscriptions.push(cx.observe(&table, |this, table, cx| {
            if this.table() == Some(&table) {
                this.update_details(cx);
            }
            cx.notify();
        }));
        self.dock.update(cx, |area, cx| {
            area.add_panel_view(panel_handle(panel.clone()), DockPlacement::Center, None, window, cx)
        });
        self.views.push(FileView { panel, table });
        self.active = self.views.len() - 1;
        self.views.len() - 1
    }

    fn activate_view(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.views.len() {
            return;
        }
        self.active = ix;
        if let ListMode::Folder(folder) = self.views[ix].table.read(cx).delegate().mode() {
            let folder = *folder;
            if folder != self.current {
                self.current = folder;
                self.folders.update(cx, |f, cx| f.reveal(folder, cx));
                self.treemap.update(cx, |t, cx| t.show(folder, cx));
            }
        }
        self.update_details(cx);
        cx.notify();
    }

    fn close_view(&mut self, panel_id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.views.iter().position(|v| v.panel.entity_id() == panel_id) else { return };
        let view = self.views.remove(ix);
        panels::unregister(panel_id);
        self.dock.update(cx, |area, cx| area.remove_panel(view.panel, window, cx));
        self.tidy_docks(window, cx);
        self.active = self.active.min(self.views.len().saturating_sub(1));
        cx.notify();
    }

    /// The view a navigation goes to: the active one unless it is pinned,
    /// else another unpinned one, else a new one.
    fn navigation_target(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let pinned = |v: &FileView, cx: &App| v.panel.read(cx).pinned;
        if let Some(view) = self.views.get(self.active)
            && !pinned(view, cx)
        {
            return self.active;
        }
        match self.views.iter().position(|v| !pinned(v, cx)) {
            Some(ix) => {
                self.active = ix;
                ix
            }
            None => self.new_view(window, cx),
        }
    }

    /// Files were marked on a list (in a list or the preview): every list
    /// and the preview show it; a list that could not be written says so.
    fn marks_changed(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        if let Some(error) = error {
            self.message = Some(error.into());
        }
        // Lists searched for or left out: that follows.
        let lists_in_use =
            !self.exclusion_editor.read(cx).lists().is_empty() || !search_chips::lists(&self.search_chips).is_empty();
        if lists_in_use {
            self.run_search(cx);
        }
        for view in &self.views {
            view.table.update(cx, |_, cx| cx.notify());
            view.panel.update(cx, |_, cx| cx.notify());
        }
        self.preview.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    /// [Space] in a list (or [F] in the details): its file in the preview, over the whole window.
    fn preview_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_panel_open(PanelKind::Preview, true, window, cx);
        self.update_details(cx);
        self.preview.update(cx, |p, cx| p.set_fullscreen(true, window, cx));
    }

    fn update_details(&mut self, cx: &mut Context<Self>) {
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        let current = self.current;
        // The preview shows the file under the cursor (or the first selected).
        let (path, is_dir, ahead) = match (&self.tree, self.table()) {
            (Some(tree), Some(table)) => {
                let list = table.read(cx).delegate();
                let node = list.cursor().filter(|n| selection.contains(n)).or_else(|| selection.first().copied());
                let tree = tree.borrow();
                // Arrowing on, the next files come into view (or the ones before).
                let ahead: Vec<PathBuf> = node
                    .and_then(|n| list.entries().iter().position(|&e| e == n))
                    .map(|at| {
                        let entries = list.entries();
                        let next = entries.iter().skip(at + 1).take(3);
                        let before = entries[..at].iter().rev().take(2);
                        next.chain(before).map(|&e| tree.path(e)).collect()
                    })
                    .unwrap_or_default();
                (node.map(|n| tree.path(n)), node.is_some_and(|n| tree.node(n).is_dir()), ahead)
            }
            _ => (None, false, Vec::new()),
        };
        self.details.update(cx, |d, cx| d.show(selection, current, cx));
        if self.panel_open(PanelKind::Preview, cx) {
            self.preview.update(cx, |p, cx| {
                p.show(path, is_dir, cx);
                p.set_ahead(ahead, cx);
            });
        }
    }

    // --- scanning ------------------------------------------------------------

    /// Reads all drives anew – for every window.
    fn start_scan(&mut self, cx: &mut Context<Self>) {
        self.index.update(cx, |index, cx| index.start_scan(cx));
    }

    /// Gives the tree of the index to all views – at the start, and when
    /// all drives were read anew. Nothing to do if they have it already.
    fn adopt_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.index.read(cx);
        let tree = index.tree(self.lens);
        if self.tree.as_ref().is_some_and(|t| t.key() == tree.key()) {
            return;
        }
        self.drives = index.drives().to_vec();
        // A new tree: what was left out one by one (by the old one's nodes) is found anew.
        let by_name = self.exclusions.as_deref().map(|e| Exclusions { nodes: Default::default(), ..e.clone() });
        tree.set_exclusions(by_name.as_ref());

        self.search = None;
        self.message = None;
        self.last_version = 0;
        self.tree = Some(tree.clone());
        // What Esc put aside keeps its words, not the old tree's folders.
        if let Some(parked) = &mut self.parked {
            parked.scope = None;
            parked.details = None;
        }
        // Nodes of the old tree mean nothing in the new one.
        self.current = 0;
        self.back.clear();
        self.forward.clear();
        self.open_soon = None;

        self.folders.update(cx, |f, cx| f.set_tree(tree.clone(), cx));
        for view in &self.views {
            let drives = self.drives.clone();
            view.table.update(cx, |t, cx| {
                t.delegate_mut().set_tree(tree.clone());
                t.refresh(cx);
            });
            view.panel.update(cx, |p, cx| p.set_tree(tree.clone(), drives, cx));
        }
        self.treemap.update(cx, |t, cx| t.set_tree(tree.clone(), cx));
        self.clipboard.update(cx, |c, cx| c.set_tree(tree.clone(), cx));
        let icons = self.icons.clone();
        self.details.update(cx, |d, cx| d.set_tree(tree, icons, cx));
        self.set_address(0, window, cx);
        cx.notify();
    }

    /// `tree` instead of the drives, for every window.
    #[cfg(test)]
    fn use_tree(&mut self, tree: platzwart_core::FsTree, window: &mut Window, cx: &mut Context<Self>) {
        self.index.update(cx, |index, cx| index.replace(tree, cx));
        self.adopt_tree(window, cx);
    }

    fn cancel_scan(&mut self, cx: &mut Context<Self>) {
        self.index.update(cx, |index, _| index.cancel_scan());
        cx.notify();
    }

    fn rescan(&mut self, dirs: &[NodeId], cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        self.index.update(cx, |index, _| index.rescan(&tree, dirs));
        self.tick(cx);
    }

    /// Pull scan results and search hits into the views.
    /// Follows changes made outside the app in the folders the lists show: a
    /// changed file gets its new size at once, a removed one goes; for new or
    /// renamed entries the folder's own entries are read again half a second
    /// after it calmed down.
    fn follow_changes(&mut self, tree: &SharedTree, cx: &mut Context<Self>) {
        let dirs: Vec<(PathBuf, bool)> = {
            let tree = tree.borrow();
            self.views
                .iter()
                .enumerate()
                .filter_map(|(ix, view)| match view.table.read(cx).delegate().mode() {
                    ListMode::Folder(id) if *id != tree.root() => Some((tree.path(*id), false)),
                    // Flat as well: only the folder itself (a whole subtree, say
                    // C:\, never rests).
                    ListMode::Flat(_) if ix == self.active && self.current != tree.root() => Some((tree.path(self.current), false)),
                    _ => None,
                })
                // Not the network: watching asks it on this thread, again and
                // again while it does not answer (F5 reads it again).
                .filter(|(dir, _)| !in_network(dir, &self.drives))
                .collect()
        };
        let Some(watcher) = self.watcher.as_mut() else { return };
        watcher.set(&dirs);
        // A burst of changes is taken a slice per tick, the rest next time.
        let changes = watcher.changes(MAX_CHANGES_PER_TICK);
        let now = std::time::Instant::now();
        let parent = |p: &std::path::Path| p.parent().map(std::path::Path::to_path_buf);
        for change in changes {
            match change {
                Change::Modified(path) => {
                    let node = tree.whole().find_path(&path);
                    match (node, std::fs::metadata(&path)) {
                        (Some(node), Ok(meta)) if meta.is_file() => {
                            let modified = meta
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map_or(0, |d| d.as_secs() as i64);
                            tree.borrow_mut().update_file(node, meta.len(), modified);
                        }
                        // Not known yet: the folder gets read again.
                        (None, Ok(_)) => {
                            if let Some(dir) = parent(&path) {
                                self.refresh_due.insert(dir, now);
                            }
                        }
                        _ => {}
                    }
                }
                Change::Removed(path) => {
                    // Saving often replaces a file; only what is really gone goes.
                    if !path.exists() {
                        let node = tree.whole().find_path(&path);
                        if let Some(node) = node {
                            tree.borrow_mut().remove(node);
                        }
                    }
                }
                Change::Created(path) => {
                    if let Some(dir) = parent(&path) {
                        self.refresh_due.insert(dir, now);
                    }
                }
                Change::Unknown(dir) => {
                    self.refresh_due.insert(dir, now);
                }
            }
        }
        let calm = std::time::Duration::from_millis(500);
        let due: Vec<PathBuf> = self.refresh_due.iter().filter(|(_, at)| at.elapsed() >= calm).map(|(dir, _)| dir.clone()).collect();
        let mut nodes = Vec::new();
        for dir in due {
            self.refresh_due.remove(&dir);
            if let Some(node) = tree.whole().find_path(&dir) {
                nodes.push(node);
            }
        }
        // Only these folders' own entries: what lies below known folders
        // stays, so it works for folders of any size and while the scan
        // still runs.
        if !nodes.is_empty() {
            self.index.update(cx, |index, _| index.relist(tree, &nodes));
        }
        // The folder shown moved along when the one above it was listed
        // again (in this window or another).
        if let Some(moved) = tree.whole().moved(self.current) {
            self.current = moved;
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        self.save_layout(cx);
        self.sync_rename_panel(cx);
        self.prepare_explorer_menu(cx);
        let Some(tree) = self.tree.clone() else { return };
        self.follow_changes(&tree, cx);
        // The index puts what its scans find into the tree (see `Index`).
        let mut busy = !self.archive_jobs.is_empty() || self.index.read(cx).busy();
        self.arrive(&tree, cx);

        let mut hits_changed = false;
        let mut finished_contents = None;
        if let Some(active) = &mut self.search
            && let Some(contents) = &mut active.contents
        {
            busy = true;
            let before = active.hits.len();
            let finished = contents.drain(&mut active.hits);
            hits_changed = active.hits.len() != before;
            if finished {
                let (searched, _) = contents.progress();
                finished_contents = Some((contents.from_memory(), searched));
                active.summary = trn!(
                    active.hits.len(),
                    "{n} match in {files} files searched",
                    "{n} matches in {files} files searched",
                    files = format::count(searched)
                );
                active.contents = None;
            }
        }
        if finished_contents.is_some() {
            self.last_content_search = finished_contents;
        }
        if hits_changed {
            self.apply_search_filter(cx);
        }

        if let Some(path) = self.pending_select.clone()
            && let Some(node) = tree.borrow().find_path(&path)
        {
            self.pending_select = None;
            self.select_in_list(node, cx);
        }
        if let Some(path) = self.start_path.clone()
            && let Some(node) = tree.borrow().find_path(&path)
        {
            self.start_path = None;
            // Found in the network: no more "looking for".
            if self.message.as_ref() == Some(&looking_for(&path)) {
                self.message = None;
            }
            self.open_soon = Some(node);
            cx.notify();
        }
        // The flat list follows a growing tree – at most every second and a
        // half, and never more often than ten times its own building time.
        let structure = tree.borrow().structure_version();
        if self.flat
            && self.search.is_none()
            && self.flat_built.as_ref().is_some_and(|built| {
                built.structure != structure && built.at.elapsed() > Duration::from_millis(1500).max(built.cost * 10)
            })
        {
            self.refresh_list(self.active, cx);
        }
        // The folder tree says whether the network is being searched – also
        // when the search found no computer at all.
        let search = Index::network_search(cx);
        if search != self.network_search {
            self.network_search = search;
            self.folders.update(cx, |f, cx| f.refresh(cx));
        }
        let version = tree.borrow().version();
        if version != self.last_version {
            self.last_version = version;
            // Entries came or went: rebuild the lists (a flat one is rebuilt
            // above, at its own pace). Only sizes changed: just draw again.
            let rebuild = structure != self.last_structure;
            self.last_structure = structure;
            if rebuild {
                self.folders.update(cx, |f, cx| f.refresh(cx));
            }
            for view in &self.views {
                view.table.update(cx, |t, cx| {
                    if rebuild && !matches!(t.delegate().mode(), ListMode::Flat(_)) {
                        t.delegate_mut().rebuild();
                    }
                    cx.notify();
                });
            }
            self.treemap.update(cx, |_, cx| cx.notify());
            self.update_details(cx);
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

    /// Connects to the remote host `name` in a panel of its own next to the
    /// Files panels (or brings up the one open).
    fn open_remote(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.remote_panels.iter().find(|r| r.read(cx).profile.name == name).cloned() {
            let id = PanelId::from(open.entity_id());
            self.dock.update(cx, |area, cx| area.select_panel(id, window, cx));
            return;
        }
        let Some(profile) = crate::hosts::find(name) else { return };
        let panel = cx.new(|cx| RemotePanel::new(profile, window, cx));
        let app = cx.entity().downgrade();
        let (folder_app, change_app) = (app.clone(), app.clone());
        panel.update(cx, |p, _| {
            p.set_local(
                Rc::new(move |cx| folder_app.upgrade().and_then(|a| a.read(cx).current_folder_path())),
                Rc::new(move |folder, cx| {
                    change_app
                        .update(cx, |this, cx| {
                            let node = this.tree.as_ref().and_then(|t| t.whole().find_path(&folder));
                            if let Some(node) = node {
                                this.rescan(&[node], cx);
                            }
                        })
                        .ok();
                }),
            );
        });
        panel.update(cx, |p, cx| p.start(window, cx));
        let panel_id = panel.entity_id();
        panels::register(
            panel_id,
            PanelFrame {
                title: tr!("Remote host"),
                roams: false,
                on_close: Rc::new(move |window, cx| {
                    app.update(cx, |this, cx| {
                        if let Some(panel) = this.remote_panel(panel_id, cx) {
                            this.dock.update(cx, |area, cx| area.remove_panel(panel, window, cx));
                        }
                        panels::unregister(panel_id);
                        this.tidy_docks(window, cx);
                    })
                    .ok();
                }),
            },
        );
        self.remote_panels.push(panel.clone());
        self.dock.update(cx, |area, cx| area.add_panel_view(panel_handle(panel), DockPlacement::Center, None, window, cx));
        cx.notify();
    }

    /// Whether a console (the one or one of their own) has the keyboard.
    fn console_focused(&self, window: &Window, cx: &App) -> bool {
        self.console.read(cx).is_focused(window, cx) || self.own_consoles.iter().any(|(c, _)| c.read(cx).is_focused(window, cx))
    }

    fn on_console_event(&mut self, from: &Entity<ConsolePanel>, event: &ConsoleEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ConsoleEvent::Detached(panel) => self.add_own_console(from, panel.clone(), window, cx),
            ConsoleEvent::Emptied => self.close_own_console(from.entity_id(), window, cx),
        }
    }

    /// A console tab made a panel of its own: into the dock, as a tab
    /// beside the console it came from (from there it may go anywhere).
    fn add_own_console(&mut self, from: &Entity<ConsolePanel>, panel: Entity<ConsolePanel>, window: &mut Window, cx: &mut Context<Self>) {
        let id = panel.entity_id();
        let app = cx.entity().downgrade();
        panels::register(
            id,
            PanelFrame {
                title: tr!("Console"),
                roams: true,
                on_close: Rc::new(move |window, cx| {
                    app.update(cx, |this, cx| this.close_own_console(id, window, cx)).ok();
                }),
            },
        );
        let subscription =
            cx.subscribe_in(&panel, window, |this, from, event: &ConsoleEvent, window, cx| this.on_console_event(from, event, window, cx));
        self.own_consoles.push((panel.clone(), subscription));
        let source = PanelId::from(from.entity_id());
        self.dock.update(cx, |area, cx| {
            let places = [DockPlacement::Bottom, DockPlacement::Center, DockPlacement::Left, DockPlacement::Right];
            let home = places.into_iter().find_map(|p| area.layout(p).and_then(|tree| tree.find_panel_node(source)).map(|node| (p, node)));
            area.add_panel_view(panel_handle(panel.clone()), home.map_or(DockPlacement::Bottom, |(p, _)| p), None, window, cx);
            if let Some((_, node)) = home {
                area.move_panel(PanelId::from(id), InsertTarget::Tabs { node, ix: None, activate: true }, window, cx);
            }
        });
        panel.update(cx, |p, cx| p.give_focus(window, cx));
        cx.notify();
    }

    /// A console of its own closed (or its last tab gone).
    fn close_own_console(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.own_consoles.iter().position(|(p, _)| p.entity_id() == id) else { return };
        let (panel, _subscription) = self.own_consoles.remove(ix);
        self.dock.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        panels::unregister(id);
        self.tidy_docks(window, cx);
        cx.notify();
    }

    fn remote_panel(&mut self, id: EntityId, cx: &App) -> Option<Entity<RemotePanel>> {
        let ix = self.remote_panels.iter().position(|p| p.entity_id() == id)?;
        let _ = cx;
        Some(self.remote_panels.remove(ix))
    }

    /// Sends files to a LocalSend device: those dropped, or the selection.
    fn send_nearby(&mut self, device: String, paths: Vec<PathBuf>, from: AnyWindowHandle, cx: &mut Context<Self>) {
        let paths = if paths.is_empty() {
            let (Some(tree), Some(table)) = (self.tree.clone(), self.table()) else { return };
            let selection = table.read(cx).delegate().selection();
            let tree = tree.borrow();
            selection.into_iter().filter(|&n| !tree.node(n).is_dir()).map(|n| tree.path(n)).collect()
        } else {
            paths.into_iter().filter(|p| p.is_file()).collect::<Vec<_>>()
        };
        if paths.is_empty() {
            self.message = Some(tr!("Select files to send (folders are not sent).").into());
            return cx.notify();
        }
        self.nearby.update(cx, |n, cx| n.send(&device, paths, from, cx));
    }

    /// A LocalSend device offers files: accept or decline.
    fn ask_offer(&mut self, offer: platzwart_localsend::Offer, window: &mut Window, cx: &mut Context<Self>) {
        let nearby = self.nearby.clone();
        let total: u64 = offer.files.iter().map(|(_, size)| size).sum();
        let names: Vec<String> = offer.files.iter().take(8).map(|(name, _)| name.clone()).collect();
        let more = offer.files.len().saturating_sub(names.len());
        let list = if more > 0 { format!("{} …", names.join(", ")) } else { names.join(", ") };
        let text = trn!(
            offer.files.len(),
            "“{device}” wants to send {n} file ({size}):",
            "“{device}” wants to send {n} files ({size}):",
            device = offer.from.alias,
            size = format::bytes(total)
        );
        let target = tr!("They go to {folder}.", folder = crate::nearby::downloads().display());
        let id = offer.id;
        let answer = |yes: bool| {
            let nearby = nearby.clone();
            move |_: &mut Window, cx: &mut App| nearby.read(cx).answer(id, yes)
        };
        let choices =
            Choices::new(vec![Choice::new(tr!("Decline"), Kind::Plain, answer(false)), Choice::new(tr!("Accept"), Kind::Plain, answer(true))], 1, cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title("LocalSend")
                .w(px(480.))
                .child(
                    v_flex()
                        .gap_2()
                        .text_sm()
                        .child(text.clone())
                        .child(div().text_xs().child(list.clone()))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(target.clone())),
                )
                .choices(&choices, window, cx)
        });
    }

    /// The dialog for the remote hosts; the tree lists them anew after "Save".
    fn manage_hosts(&mut self, select: Option<&str>, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let folders = self.folders.clone();
        crate::host_dialog::open(
            select,
            new,
            window,
            cx,
            Rc::new(move |_, cx| {
                folders.update(cx, |f, cx| f.refresh(cx));
            }),
        );
    }

    /// The folder shown, as a path (`None` on "This PC").
    fn current_folder_path(&self) -> Option<PathBuf> {
        let tree = self.tree.as_ref()?.borrow();
        (self.current != tree.root()).then(|| tree.path(self.current))
    }

    fn open_folder(&mut self, node: NodeId, origin: Origin, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if !tree.borrow().node(node).is_dir() {
            return;
        }
        let ix = self.navigation_target(window, cx);
        if origin != Origin::Shortcut {
            self.folders.update(cx, |f, cx| f.record_visit(node, cx));
        }
        if origin != Origin::History && node != self.current {
            self.back.push(self.current);
            self.forward.clear();
        }
        // A list from the details panel ("JPG files in …") belongs to its
        // folder: going up (or anywhere outside it) ends it.
        if self.search.as_ref().is_some_and(|s| s.from_details && leaves(&tree.borrow(), s.scope, node)) {
            self.clear_search(cx);
        }
        self.current = node;
        // A network drive or a folder in the network is read now if it
        // waits for that; the network looks for its computers.
        self.index.update(cx, |index, _| index.open(&tree, node));
        self.refresh_list(ix, cx);
        self.views[ix].table.update(cx, |t, cx| {
            t.scroll_to_row(0, cx);
            cx.notify();
        });
        if origin != Origin::FolderTree && origin != Origin::Shortcut {
            self.folders.update(cx, |f, cx| f.reveal(node, cx));
        }
        if origin != Origin::Treemap {
            self.treemap.update(cx, |t, cx| t.show(node, cx));
        }
        self.set_address(node, window, cx);
        self.update_details(cx);
        // A folder that may not be read: offer to open it with administrator
        // rights (only when opened, never while scanning; once per folder).
        // Not in the network: it may not answer for long, and administrator
        // rights do not help there.
        let path = tree.borrow().path(node);
        if node != tree.borrow().root()
            && !in_network(&path, &self.drives)
            && shell::is_locked(&path)
            && self.access_asked.insert(path.clone())
        {
            self.offer_elevation(path, window, cx);
        }
        cx.notify();
    }

    /// "No access": a dialog offering a Platzwart with administrator rights
    /// there (Windows asks first) – or only a note where that cannot be.
    fn offer_elevation(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        if !shell::can_elevate() {
            self.message = Some(tr!("No access to “{name}”.", name = name).into());
            return;
        }
        let weak = cx.entity().downgrade();
        let elevate = move |window: &mut Window, cx: &mut App| {
            let Some(app) = weak.upgrade() else { return };
            let say = |weak: &WeakEntity<Platzwart>, text: String, cx: &mut AsyncApp| {
                weak.update(cx, |this, cx| {
                    this.message = Some(text.into());
                    cx.notify();
                })
                .ok();
            };
            // What this window holds goes over; once the new one has it,
            // this window closes.
            let file = match app.read(cx).handover(window, cx).write() {
                Ok(file) => file,
                Err(err) => {
                    let text = tr!("Could not start as administrator: {error}", error = err);
                    app.update(cx, |this, cx| {
                        this.message = Some(text.into());
                        cx.notify();
                    });
                    return;
                }
            };
            let started = shell::open_elevated(path.clone(), file.clone(), crate::explorer_menu::window_handle(window));
            let weak = weak.clone();
            let this_window = window.window_handle();
            cx.spawn(async move |cx| {
                let result = started.await;
                if let Ok(true) = result {
                    // This window goes over; the others stay (with none
                    // left, this Platzwart ends).
                    return cx.update(|cx| {
                        this_window.update(cx, |_, window, _| window.remove_window()).ok();
                    });
                }
                crate::handover::remove(&file);
                match result {
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(err) => say(&weak, tr!("Could not start as administrator: {error}", error = err), cx),
                    Ok(_) => say(&weak, tr!("Platzwart did not start with administrator rights.").to_string(), cx),
                }
            })
            .detach();
        };
        let choices = Choices::new(
            vec![
                Choice::cancel(tr!("Cancel")),
                Choice::new(tr!("Open as administrator"), Kind::Plain, elevate).icon(IconName::ShieldCheck),
            ],
            1,
            cx,
        );
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(tr!("No access"))
                .w(px(460.))
                .child(
                    v_flex()
                        .gap_2()
                        .text_sm()
                        .child(tr!("Platzwart may not open “{name}”.", name = name))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(tr!(
                            "Windows can open it with administrator rights: Platzwart starts again with them and goes on where you are now; this window closes."
                        ))),
                )
                .choices(&choices, window, cx)
        });
    }

    /// What this run holds beyond the settings, for the Platzwart that goes
    /// on in its place (see `crate::handover`).
    fn handover(&self, window: &Window, cx: &App) -> Handover {
        let tree = self.tree.as_ref().map(|t| t.borrow());
        let folder = |node: NodeId| tree.as_ref().filter(|t| node != t.root()).map(|t| t.path(node));
        let (terms, typed) = self.search_terms.read(cx).state(cx);
        let search = handover::Search {
            line: self.search_line.read(cx).value().to_string(),
            expanded: self.search_expanded,
            terms,
            typed,
            chips: self.search_chips.iter().map(|c| (c.kind.label(), c.on)).collect(),
            regex: self.flags.regex,
            case_sensitive: self.flags.case_sensitive,
            whole_word: self.flags.whole_word,
            contents: self.flags.contents,
            // A list from the details panel is no search to repeat.
            scope: self.search.as_ref().filter(|s| !s.from_details).map(|s| folder(s.scope)),
        };
        let views = self
            .views
            .iter()
            .enumerate()
            .map(|(ix, view)| {
                let list = view.table.read(cx).delegate();
                let shown = match list.mode() {
                    ListMode::Folder(node) if ix != self.active => *node,
                    _ => self.current,
                };
                handover::View {
                    folder: folder(shown),
                    pinned: view.panel.read(cx).pinned,
                    sort: list.sort_choices().into_iter().find(|(_, sorted)| *sorted).map(|(title, _)| title.to_string()),
                    descending: list.is_descending(),
                }
            })
            .collect();
        Handover {
            settings: browse::config_dir(),
            window: Some(window.window_bounds()),
            search,
            exclusions_on: self.exclusion_editor.read(cx).is_active(),
            flat: self.flat && !self.flat_by_search,
            views,
            active: self.active,
            back: self.back.iter().map(|&n| folder(n)).collect(),
            forward: self.forward.iter().map(|&n| folder(n)).collect(),
        }
    }

    /// Opens `folder` once the scan has found it (the folder from the
    /// command line, or of the window Ctrl+N was pressed in).
    pub fn start_at(&mut self, folder: PathBuf) {
        self.start_path = Some(folder);
    }

    /// Ctrl+N: another window, on the folder shown here, a little offset.
    fn open_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.tree.as_ref().map(|t| t.borrow()).filter(|t| self.current != t.root()).map(|t| t.path(self.current));
        let mut bounds = window.bounds();
        bounds.origin += point(px(32.), px(32.));
        crate::app_window::open(Some(WindowBounds::Windowed(bounds)), folder, None, cx);
    }

    /// Goes on where the Platzwart that started this one was (see
    /// `crate::handover`): what can be set now is set now; folders once the
    /// scan has found them, the way back and the search once it is done.
    pub fn take_over(&mut self, handover: Handover, window: &mut Window, cx: &mut Context<Self>) {
        let search = handover.search;
        self.flags = SearchFlags {
            regex: search.regex,
            case_sensitive: search.case_sensitive,
            whole_word: search.whole_word,
            contents: search.contents,
        };
        self.search_expanded = search.expanded;
        self.search_line.update(cx, |input, cx| input.set_value(search.line.clone(), window, cx));
        self.search_terms.update(cx, |terms, cx| terms.restore(search.terms, &search.typed, window, cx));
        self.search_chips =
            search.chips.iter().filter_map(|(label, on)| ChipKind::parse(label).map(|kind| Chip { kind, on: *on })).collect();
        if handover.exclusions_on {
            // Quietly: told, the app would search at once – in a tree
            // just begun.
            self.exclusion_editor.update(cx, |e, cx| e.restore_active(true, cx));
            let (_, exclusions) = self.search_options(cx);
            self.apply_exclusions(exclusions, cx);
        }
        if handover.flat {
            self.flat = true;
            self.flat_by_search = false;
        }
        // As many Files panels, sorted the same way; the active one shows the
        // folder from the command line.
        while self.views.len() < handover.views.len() {
            self.new_view(window, cx);
        }
        let mut folders = Vec::new();
        for (ix, view) in handover.views.into_iter().enumerate() {
            let FileView { panel, table } = &self.views[ix];
            panel.update(cx, |p, cx| {
                p.pinned = view.pinned;
                cx.notify();
            });
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                if let Some(sort) = &view.sort {
                    list.sort_by_title(sort);
                }
                list.set_descending(view.descending);
                t.refresh(cx);
            });
            if ix != handover.active
                && let Some(folder) = view.folder
            {
                folders.push((ix, folder));
            }
        }
        self.active = handover.active.min(self.views.len().saturating_sub(1));
        self.arriving = Some(Arriving { views: folders, back: handover.back, forward: handover.forward, scope: search.scope });
        cx.notify();
    }

    /// What came over (see `take_over`), as far as the scan has found it:
    /// the other lists' folders one by one; once it is done, the way back
    /// and forward and the search.
    fn arrive(&mut self, tree: &SharedTree, cx: &mut Context<Self>) {
        let Some(arriving) = &mut self.arriving else { return };
        let views = &self.views;
        arriving.views.retain(|(ix, folder)| {
            let Some(node) = tree.borrow().find_path(folder) else { return true };
            if let Some(view) = views.get(*ix) {
                view.table.update(cx, |t, cx| {
                    t.delegate_mut().set_mode(ListMode::Folder(node));
                    t.refresh(cx);
                });
            }
            false
        });
        if self.index.read(cx).scanning().is_some() {
            return;
        }
        let Some(arriving) = self.arriving.take() else { return };
        let find = |folder: &Option<PathBuf>| {
            let tree = tree.borrow();
            folder.as_ref().map_or(Some(tree.root()), |f| tree.find_path(f))
        };
        // Folders opened meanwhile come after those handed over.
        let navigated = !self.back.is_empty();
        let mut back: Vec<NodeId> = arriving.back.iter().filter_map(find).collect();
        back.append(&mut self.back);
        self.back = back;
        if !navigated {
            self.forward = arriving.forward.iter().filter_map(find).collect();
        }
        match arriving.scope {
            // The search again, where it was (unless one was started meanwhile).
            Some(scope) if self.search.is_none() => {
                let scope = find(&scope).unwrap_or_else(|| tree.borrow().root());
                self.search = Some(ActiveSearch { scope, hits: Vec::new(), contents: None, summary: String::new(), from_details: false });
                self.run_search(cx);
            }
            // Lists among the exclusions: their files, now all found.
            _ if self.exclusion_editor.read(cx).is_active() => {
                let (_, exclusions) = self.search_options(cx);
                self.apply_exclusions(exclusions, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Back (`forward == false`) or forward in the history, skipping
    /// folders that are gone.
    fn go_history(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        loop {
            let next = if forward { self.forward.pop() } else { self.back.pop() };
            let Some(node) = next else { return };
            // Moved along when the folder above it was listed again.
            let node = tree.borrow().moved(node).unwrap_or(node);
            if tree.borrow().node(node).removed {
                continue;
            }
            if forward { self.back.push(self.current) } else { self.forward.push(self.current) }
            self.open_folder(node, Origin::History, window, cx);
            return;
        }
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
            if node == tree.root() || Some(node) == tree.network() {
                crate::model::display_name(&tree, node).to_string()
            } else {
                tree.path(node).display().to_string()
            }
        };
        // The whole path in the window title too.
        window.set_window_title(&format!("{text} – Platzwart"));
        self.address.update(cx, |input, cx| input.set_value(text, window, cx));
        let name = crate::model::display_name(&tree.borrow(), node).to_string();
        self.search_line.update(cx, |input, cx| input.set_placeholder(tr!("Search {name}", name = name), window, cx));
    }

    fn go_to_typed_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let text = self.address.read(cx).value().trim().to_string();
        let found = {
            let tree = tree.borrow();
            let network = tree.network();
            if text.is_empty() || text == crate::model::display_name(&tree, tree.root()) || text == tree.display_name(tree.root()) {
                Some(tree.root())
            } else if network.is_some_and(|n| text == crate::model::display_name(&tree, n) || text == tree.display_name(n)) {
                network
            } else {
                tree.find_path(&PathBuf::from(&text))
            }
        };
        // In the network: what is missing on the way is looked for first.
        if found.is_none()
            && let Some(unc) = UncPath::parse(&text)
        {
            self.go_to_network(unc, cx);
            return;
        }
        match found {
            Some(node) if tree.borrow().node(node).is_dir() => self.open_folder(node, Origin::Other, window, cx),
            Some(node) => {
                if let Some(parent) = self.parent_of(node) {
                    self.open_folder(parent, Origin::Other, window, cx);
                    self.select_in_list(node, cx);
                }
            }
            None => {
                self.message = Some(tr!("“{path}” not found (not scanned yet?)", path = text).into());
                cx.notify();
            }
        }
    }

    /// Goes to `path` in the network once it is in the tree: the index looks
    /// for what is missing on the way (see `Index::reach`); what cannot be
    /// reached comes back as a message (see `network_trouble`).
    fn go_to_network(&mut self, path: UncPath, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let target = path.path();
        self.message = Some(looking_for(&target));
        self.start_path = Some(target);
        self.index.update(cx, |index, cx| index.reach(&tree, path, cx));
        cx.notify();
    }

    /// A place in the network cannot be reached: the window that wanted to
    /// go there (or shows it) says why.
    fn network_trouble(&mut self, trouble: &Trouble, cx: &mut Context<Self>) {
        let below = |path: &std::path::Path| {
            UncPath::parse(&path.to_string_lossy()).is_some_and(|p| crate::index::network::below(&p, &trouble.path))
        };
        let wanted = self.start_path.as_deref().is_some_and(below);
        let shown = self
            .current_folder_path()
            .is_some_and(|p| p.to_string_lossy().to_lowercase() == trouble.path.to_string_lossy().to_lowercase());
        if !wanted && !shown {
            return;
        }
        if wanted {
            self.start_path = None;
        }
        let path = trouble.path.display();
        self.message = Some(
            match &trouble.error {
                Some(error) => tr!("“{path}” cannot be reached: {error}", path = path, error = error),
                None => tr!("“{path}” not found", path = path),
            }
            .into(),
        );
        cx.notify();
    }

    /// `nodes` (from the details panel: the files of a type …) as a filter
    /// on the tree and the lists, shown flat, largest first.
    fn show_files(&mut self, title: &str, nodes: Vec<NodeId>, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.navigation_target(window, cx);
        self.activate_view(ix, cx);
        let count = nodes.len() as u64;
        let summary = trn!(count, "{title}: {n} file", "{title}: {n} files", title = title);
        self.search = Some(ActiveSearch { scope: self.current, hits: nodes, contents: None, summary, from_details: true });
        if !self.flat {
            self.flat = true;
            self.flat_by_search = true;
        }
        self.apply_search_filter(cx);
        self.views[ix].table.update(cx, |t, cx| {
            let list = t.delegate_mut();
            list.sort_by_title(tr!("Size"));
            list.set_descending(true);
            t.refresh(cx);
            t.scroll_to_row(0, cx);
            cx.notify();
        });
        cx.notify();
    }

    /// What list `ix` shows: the folder (restricted to the matches while
    /// searching), or – flat – all files below it (the matches below it).
    fn refresh_list(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let Some(view) = self.views.get(ix) else { return };
        let started = std::time::Instant::now();
        let mode = if self.flat { ListMode::Flat(self.flat_entries(&tree.borrow())) } else { ListMode::Folder(self.current) };
        view.table.update(cx, |t, cx| {
            let list = t.delegate_mut();
            let refresh = std::mem::discriminant(list.mode()) != std::mem::discriminant(&mode);
            if *list.mode() != mode {
                list.set_mode(mode);
            }
            if refresh {
                t.refresh(cx);
            }
            cx.notify();
        });
        if self.flat {
            let structure = tree.borrow().structure_version();
            self.flat_built = Some(FlatBuilt { at: std::time::Instant::now(), structure, cost: started.elapsed() });
        }
    }

    /// The entries of the flat list: the files below the folder shown, or
    /// while searching the matches below it.
    fn flat_entries(&self, tree: &TreeView) -> Vec<NodeId> {
        let current = self.current;
        if let Some(active) = &self.search {
            if current == tree.root() {
                return active.hits.clone();
            }
            return active.hits.iter().copied().filter(|&n| tree.ancestors_and_self(n).any(|a| a == current)).collect();
        }
        let mut files = Vec::new();
        let mut stack = vec![current];
        while let Some(id) = stack.pop() {
            for child in tree.live_children(id) {
                if tree.node(child).is_dir() {
                    stack.push(child);
                } else {
                    files.push(child);
                }
            }
        }
        files
    }

    fn toggle_flat(&mut self, cx: &mut Context<Self>) {
        self.flat = !self.flat;
        // Switched by hand: stays so when the search ends.
        self.flat_by_search = false;
        self.refresh_list(self.active, cx);
        cx.notify();
    }

    fn select_in_list(&mut self, node: NodeId, cx: &mut Context<Self>) {
        if let Some(table) = self.table().cloned() {
            table.update(cx, |t, cx| {
                t.delegate_mut().select_only(node);
                if let Some(row) = t.delegate().row_of(node) {
                    t.scroll_to_row(row, cx);
                }
                cx.notify();
            });
        }
        self.treemap.update(cx, |t, cx| t.highlight(Some(node), cx));
    }

    /// Double-click or Enter: open folders here, files with their program.
    fn activate(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let (is_dir, path) = {
            let tree = tree.borrow();
            (tree.node(node).is_dir(), tree.path(node))
        };
        let list = {
            let tree = tree.borrow();
            crate::marks::list_name(tree.name(node)).map(|name| {
                let folder = tree.node(node).parent;
                let title = tr!("List “{name}” in “{folder}”", name = name, folder = tree.display_name(folder));
                (title, crate::marks::files_of(&tree, node))
            })
        };
        if is_dir {
            // Inside a pinned panel, opening a folder also goes to another panel.
            self.open_folder(node, Origin::Other, window, cx);
        } else if let Some((title, files)) = list {
            // A file list opened here: the files on it, as a list of their own.
            self.show_files(&title, files, window, cx);
        } else {
            shell::open(&path, cx);
        }
    }

    // --- commands ------------------------------------------------------------

    /// The entries a command on `node` applies to: the active list's
    /// selection if `node` is part of it, else just `node`.
    fn targets(&self, node: NodeId, cx: &App) -> Vec<NodeId> {
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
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
            Command::Decrypt => self.decrypt(path.clone(), window, cx),
            Command::OpenConsole | Command::OpenTerminal => {
                // A file: the folder it is in.
                let dir = if tree.borrow().node(node).is_dir() { path.clone() } else { path.parent().map(PathBuf::from).unwrap_or_default() };
                if command == Command::OpenConsole {
                    self.set_panel_open(PanelKind::Console, true, window, cx);
                    self.console.update(cx, |c, cx| c.open_at(dir, window, cx));
                } else if let Err(err) = console_panel::open_external(&dir) {
                    self.message = Some(tr!("No terminal could be opened: {error}", error = err).into());
                }
            }
            Command::CopyPath => {
                let text: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n")));
                self.message = Some(trn!(paths.len(), "{n} path copied", "{n} paths copied").into());
            }
            Command::Properties => shell::properties(&path),
            Command::RunProgram(ix) => {
                if let Some(program) = crate::menu_custom::program(ix)
                    && let Err(err) = shell::start_program(&program.path, &paths)
                {
                    self.message = Some(tr!("“{name}” could not be started: {error}", name = program.label, error = err).into());
                }
            }
            Command::Rename if targets.len() > 1 => self.open_rename_panel(&targets, window, cx),
            Command::Rename => {
                if !self.start_inline_rename(node, window, cx) {
                    self.open_rename_dialog(node, window, cx);
                }
            }
            Command::Pin => self.folders.update(cx, |f, cx| f.pin(&path, cx)),
            Command::Rescan => self.rescan(&[node], cx),
            // Shift+Del – or Shift with a click on "Delete" – deletes for good.
            Command::Trash | Command::Delete => {
                let erase = command == Command::Delete || window.modifiers().shift;
                self.ask_delete(&targets, erase, window, cx);
            }
            Command::Copy | Command::Cut => self.copy_to_clipboard(&targets, &paths, command == Command::Cut, cx),
            Command::Paste => {
                // Into the folder itself, or into the folder a file sits in.
                let dest = if tree.borrow().node(node).is_dir() { node } else { tree.borrow().node(node).parent };
                match platzwart_shell::files_from_clipboard() {
                    Some(files) => {
                        let op = if files.cut { FileOp::Move } else { FileOp::Copy };
                        // Copied while something was hidden: only what was shown.
                        let dest_path = tree.borrow().path(dest);
                        let shown = self.clip.as_ref().filter(|clip| clip.is_on(&files.paths)).map(|clip| clip.pairs(&dest_path));
                        self.transfer(op, files.paths, shown, dest, files.cut, cx);
                    }
                    None => self.message = Some(tr!("No files on the clipboard").into()),
                }
            }
            Command::Archive => self.open_archive_dialog(&targets, window, cx),
            Command::Extract { into_folder } => self.extract_archives(&targets, into_folder, cx),
            Command::New(kind) => {
                let folder = if tree.borrow().node(node).is_dir() { node } else { tree.borrow().node(node).parent };
                self.new_entry_in(kind, folder, window, cx);
            }
        }
        cx.notify();
    }

    /// Puts `paths` (of `targets`) on the clipboard, to be copied or (`cut`)
    /// moved. While exclusions or a search hide something in them, notes
    /// what is shown: a paste in Platzwart takes only that along.
    fn copy_to_clipboard(&mut self, targets: &[NodeId], paths: &[PathBuf], cut: bool, cx: &mut Context<Self>) {
        use crate::clip_plan::Noted;
        let Some(tree) = self.tree.clone() else { return };
        let hits: Option<std::collections::HashSet<NodeId>> = self.search.as_ref().map(|s| s.hits.iter().copied().collect());
        let filtering = self.exclusions.is_some() || hits.is_some();
        let noted = crate::clip_plan::note(&tree.borrow(), targets, hits.as_ref(), filtering);
        let clip = match noted {
            Noted::Nothing => {
                self.message = Some(tr!("Nothing shown to copy – what is in it is hidden.").into());
                return;
            }
            Noted::Unread => {
                self.message = Some(tr!("Not every folder is read completely yet – copy again in a moment.").into());
                return;
            }
            Noted::All => None,
            Noted::Shown(clip) => Some(clip),
        };
        let n = paths.len();
        let mut message = match platzwart_shell::copy_files_to_clipboard(paths, cut) {
            Ok(()) if cut => trn!(n, "{n} item cut – paste with Ctrl+V", "{n} items cut – paste with Ctrl+V"),
            Ok(()) => trn!(n, "{n} item copied – paste with Ctrl+V", "{n} items copied – paste with Ctrl+V"),
            Err(err) => {
                self.message = Some(tr!("Clipboard: {error}", error = err).into());
                return;
            }
        };
        if let Some(clip) = &clip {
            let size = platzwart_core::format::bytes(clip.kept_bytes);
            message.push(' ');
            message.push_str(&if cut {
                trn!(clip.kept_files, "Only what is shown goes along: {n} hidden file ({size}) stays.", "Only what is shown goes along: {n} hidden files ({size}) stay.", size = size)
            } else {
                trn!(clip.kept_files, "Only what is shown goes along: {n} hidden file ({size}) is left out.", "Only what is shown goes along: {n} hidden files ({size}) are left out.", size = size)
            });
        }
        self.clipboard.update(cx, |c, cx| c.set_note(clip.clone(), cx));
        self.clip = clip;
        self.message = Some(message.into());
    }

    /// Copy or move `sources` into `dest` with Explorer's own progress and
    /// conflict dialogs, then read the touched folders again. `shown`: of
    /// the sources only these entries, each to its own new path (see
    /// `clip_plan`).
    fn transfer(
        &mut self,
        op: FileOp,
        sources: Vec<PathBuf>,
        shown: Option<Vec<(PathBuf, PathBuf)>>,
        dest: NodeId,
        clear_clipboard: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.tree.clone() else { return };
        if sources.is_empty() || shown.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        let dest_path = tree.borrow().path(dest);
        // Folders whose contents change: the target, and for a move the
        // folders the entries leave.
        let mut affected = vec![dest];
        if op == FileOp::Move {
            let tree = tree.whole();
            let leaving: Vec<&PathBuf> = match &shown {
                Some(pairs) => pairs.iter().map(|(source, _)| source).collect(),
                None => sources.iter().collect(),
            };
            affected.extend(leaving.into_iter().filter_map(|s| s.parent().and_then(|p| tree.find_path(p))));
        }
        let count = sources.len();
        let dest_name = dest_path.display().to_string();
        self.message = Some(
            if op == FileOp::Move {
                trn!(count, "Moving {n} item to {dest} …", "Moving {n} items to {dest} …", dest = dest_name)
            } else {
                trn!(count, "Copying {n} item to {dest} …", "Copying {n} items to {dest} …", dest = dest_name)
            }
            .into(),
        );

        // What undo may take back, decided before anything happens: only
        // what lands where nothing was. A name taken already (Explorer asks,
        // replaces or picks another name) is left out, so undo never touches
        // what was there before. Moves: the pairs whose target is free;
        // copies: what is new there, whole.
        let results: Vec<(PathBuf, PathBuf)> = match &shown {
            Some(pairs) => pairs.clone(),
            None => sources.iter().filter_map(|s| Some((s.clone(), dest_path.join(s.file_name()?)))).collect(),
        };
        let results: Vec<(PathBuf, PathBuf)> = results.into_iter().filter(|(_, to)| std::fs::symlink_metadata(to).is_err()).collect();
        let copies = crate::clip_plan::copies(&sources, &dest_path);
        let only_shown = shown.is_some();
        let work = cx.background_executor().spawn({
            let dest_path = dest_path.clone();
            async move {
                match shown {
                    Some(pairs) => platzwart_shell::file_operation_each(op, &pairs, OpUi::Explorer),
                    None => platzwart_shell::file_operation(op, &sources, &dest_path, OpUi::Explorer),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                this.message = Some(match result {
                    Ok(outcome) if outcome.aborted => tr!("Operation cancelled").to_string(),
                    Ok(_) => {
                        if clear_clipboard {
                            let _ = platzwart_shell::clear_file_clipboard();
                        }
                        // Nothing landed where nothing was: nothing to undo.
                        if op == FileOp::Move && !results.is_empty() {
                            this.history.push(trn!(count, "Move {n} item", "Move {n} items"), undo::moved(results));
                        } else if op != FileOp::Move && !copies.is_empty() {
                            this.history.push(trn!(count, "Copy {n} item", "Copy {n} items"), undo::Entry::Copied(copies));
                        }
                        let done = if op == FileOp::Move {
                            trn!(count, "{n} item moved to {dest}", "{n} items moved to {dest}", dest = dest_name)
                        } else {
                            trn!(count, "{n} item copied to {dest}", "{n} items copied to {dest}", dest = dest_name)
                        };
                        if only_shown { format!("{done} – {}", tr!("only what was shown")) } else { done }
                    }
                    Err(err) => tr!("Error: {error}", error = err),
                }
                .into());
                this.rescan(&affected, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Asks before `targets` go – to the Recycle Bin, or for good (`erase`);
    /// drives never do. Only what is shown goes: of a folder holding
    /// something hidden (exclusions, or not among the matches of a search)
    /// its entries shown, and the question says what stays. On yes they go –
    /// found again by their paths, the tree may be a new one then.
    fn ask_delete(&mut self, targets: &[NodeId], erase: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let hits: Option<std::collections::HashSet<NodeId>> = self.search.as_ref().map(|s| s.hits.iter().copied().collect());
        let filtering = self.exclusions.is_some() || hits.is_some();
        let (question, paths) = {
            let tree = tree.borrow();
            let targets: Vec<NodeId> = targets.iter().copied().filter(|&node| tree.node(node).parent != tree.root()).collect();
            if targets.is_empty() {
                return;
            }
            let plan = crate::trash_dialog::plan(&tree, &targets, hits.as_ref(), filtering);
            if plan.entries.is_empty() {
                self.message = Some(tr!("Nothing shown to delete – what is in it is hidden.").into());
                cx.notify();
                return;
            }
            (crate::trash_dialog::question(&tree, &targets, &plan, erase), crate::trash_dialog::paths(&tree, &plan.entries))
        };
        let weak = cx.entity().downgrade();
        let _ = crate::trash_dialog::ask(question, window, cx, move |erase, window, cx| {
            let paths = paths.clone();
            weak.update(cx, |this, cx| this.delete_paths(paths, erase, window, cx)).ok();
        });
    }

    /// Deletes `paths` on a thread of its own (many entries, large folders
    /// take a while); then the tree follows what is gone.
    fn delete_paths(&mut self, paths: Vec<PathBuf>, erase: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.message = Some(if erase { tr!("Deleting …") } else { tr!("Moving to the Recycle Bin …") }.into());
        cx.notify();
        let at = undo::now();
        let work = cx.background_executor().spawn(async move {
            let result = if erase { shell::erase_all(&paths) } else { shell::trash_all(&paths) };
            // What went, as the disk tells.
            let gone: Vec<PathBuf> = paths.into_iter().filter(|p| std::fs::symlink_metadata(p).is_err()).collect();
            (gone, result)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (gone, result) = work.await;
            this.update_in(cx, |this, window, cx| this.deleted(gone, result, erase, at, window, cx)).ok();
        })
        .detach();
    }

    fn deleted(&mut self, gone: Vec<PathBuf>, result: Result<(), String>, erase: bool, at: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        for path in &gone {
            let node = tree.whole().find_path(path);
            if let Some(node) = node {
                tree.borrow_mut().remove(node);
            }
        }
        let done = gone.len();
        self.message = Some(match result {
            Err(err) => tr!("Not everything could be deleted: {error}", error = err).into(),
            Ok(()) if erase => trn!(done, "{n} item deleted for good", "{n} items deleted for good").into(),
            Ok(()) => trn!(done, "{n} item moved to the Recycle Bin", "{n} items moved to the Recycle Bin").into(),
        });
        if done > 0 {
            if !erase {
                self.history.push(trn!(done, "Delete {n} item", "Delete {n} items"), undo::Entry::Trashed { paths: gone, at });
            }
            if tree.borrow().ancestors_and_self(self.current).any(|a| tree.borrow().node(a).removed) {
                let alive = tree.borrow().ancestors_and_self(self.current).find(|&a| !tree.borrow().node(a).removed);
                if let Some(alive) = alive {
                    self.open_folder(alive, Origin::Other, window, cx);
                }
            }
            self.tick(cx);
        }
        cx.notify();
    }

    /// Explorer's rule: same drive moves, another drive copies; Ctrl forces
    /// copy, Shift forces move.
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
        self.transfer(op, paths, None, dest, false, cx);
    }

    /// Renames in place in the active list, if `node` is in it.
    fn start_inline_rename(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(table) = self.table().cloned() else { return false };
        let Some(row) = table.read(cx).delegate().row_of(node) else { return false };
        table.update(cx, |t, cx| {
            t.scroll_to_row(row, cx);
            crate::file_list::start_edit(t, node, window, cx);
        });
        true
    }

    fn open_rename_dialog(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if tree.borrow().node(node).parent == tree.borrow().root() {
            return; // Drives are not renamed here.
        }
        let name = tree.borrow().name(node).to_string();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let weak = cx.entity().downgrade();

        // Enter in the field: the dialog's main action (see `dialog_choices`).
        let rename = {
            let input = input.clone();
            move |window: &mut Window, cx: &mut App| {
                let new_name = input.read(cx).value().to_string();
                weak.update(cx, |this, cx| this.finish_rename(node, &new_name, window, cx)).ok();
            }
        };
        let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::new(tr!("Rename"), Kind::Plain, rename)], 1, cx);
        let dialog_input = input.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog.title(tr!("Rename")).w(px(420.)).child(Input::new(&dialog_input)).choices(&choices, window, cx)
        });
        window.focus(&input.focus_handle(cx), cx);
    }

    // --- bulk rename and undo ----------------------------------------------------

    /// What the rename panel works on: `targets`, or with nothing selected the
    /// entries the active list shows; while searching, a selected folder
    /// stands for the matches in it.
    fn rename_paths(&self, targets: &[NodeId], cx: &App) -> Vec<PathBuf> {
        let Some(tree) = self.tree.clone() else { return Vec::new() };
        let shown: Vec<NodeId>;
        let targets = if targets.is_empty() {
            shown = self.table().map(|t| t.read(cx).delegate().entries().to_vec()).unwrap_or_default();
            &shown[..]
        } else {
            targets
        };
        {
            let tree = tree.borrow();
            // While searching, a selected folder stands for the matches in it:
            // those are renamed (flat), not the folder.
            let targets: Vec<NodeId> = match &self.search {
                Some(active) => {
                    let hits: std::collections::HashSet<NodeId> = active.hits.iter().copied().collect();
                    let mut expanded = Vec::new();
                    for &target in targets {
                        if hits.contains(&target) || !tree.node(target).is_dir() {
                            expanded.push(target);
                        } else {
                            expanded.extend(active.hits.iter().copied().filter(|&h| tree.ancestors_and_self(h).skip(1).any(|a| a == target)));
                        }
                    }
                    expanded.sort_unstable();
                    expanded.dedup();
                    expanded
                }
                None => targets.to_vec(),
            };
            targets.iter().filter(|&&n| tree.node(n).parent != tree.root()).map(|&n| tree.path(n)).collect()
        }
    }

    /// Opens the rename panel (docked at the bottom) for `targets` (see
    /// `rename_paths`).
    fn open_rename_panel(&mut self, targets: &[NodeId], window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.rename_paths(targets, cx);
        self.rename_sync = self.rename_fingerprint(cx);
        let panel = self.rename.clone();
        let docked = self.dock.read(cx).panel(PanelId::from(panel.entity_id())).is_some();
        if !docked {
            self.dock.update(cx, |area, cx| {
                if area.has_dock(DockPlacement::Bottom) {
                    area.add_panel_view(panel_handle(panel.clone()), DockPlacement::Bottom, None, window, cx);
                } else {
                    area.set_dock(DockPlacement::Bottom, DockLayout::tabs().panel_view(panel_handle(panel.clone()), cx), window, cx);
                    area.set_dock_size(DockPlacement::Bottom, px(300.), window, cx);
                }
            });
            self.tidy_docks(window, cx);
        }
        panel.update(cx, |p, cx| p.set_entries(paths, window, cx));
        cx.notify();
    }

    /// A cheap fingerprint of what the rename panel would take now, to
    /// follow changes without recomputing every tick.
    fn rename_fingerprint(&self, cx: &App) -> Option<RenameFingerprint> {
        let list = self.table()?.read(cx).delegate();
        let selection = list.selection();
        let entries = list.entries();
        let hits = self.search.as_ref().map_or(0, |s| s.hits.len());
        Some((selection.len(), entries.len(), selection.first().copied(), entries.first().copied(), self.current, hits))
    }

    /// Explorer's menu for the selection and the folder shown is read ahead,
    /// so a context menu need not wait for it.
    fn prepare_explorer_menu(&mut self, cx: &mut Context<Self>) {
        if !explorer_menu::SUPPORTED {
            return;
        }
        let Some(tree) = self.tree.clone() else { return };
        let selection: Vec<NodeId> = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        let key = (selection, self.current);
        if self.explorer_prepared.as_ref() == Some(&key) {
            return;
        }
        let (folder, paths) = {
            let tree = tree.borrow();
            let folder = (key.1 != tree.root()).then(|| tree.path(key.1));
            (folder, key.0.iter().take(500).map(|&n| tree.path(n)).collect::<Vec<_>>())
        };
        self.explorer_prepared = Some(key);
        if let Some(folder) = folder {
            explorer_menu::prepare(vec![folder], cx);
        }
        explorer_menu::prepare(paths, cx);
    }

    /// While the rename panel previews, it follows the selection and the list.
    fn sync_rename_panel(&mut self, cx: &mut Context<Self>) {
        let panel = self.rename.clone();
        if self.dock.read(cx).panel(PanelId::from(panel.entity_id())).is_none() || !panel.read(cx).is_previewing() {
            return;
        }
        let fingerprint = self.rename_fingerprint(cx);
        if fingerprint == self.rename_sync {
            return;
        }
        self.rename_sync = fingerprint;
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        let paths = self.rename_paths(&selection, cx);
        panel.update(cx, |p, cx| p.follow_entries(paths, cx));
    }

    fn close_rename_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.rename.clone();
        self.dock.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        self.tidy_docks(window, cx);
        cx.notify();
    }

    /// The rename panel renamed entries: remember it for undo, read the
    /// folders again.
    fn renamed(&mut self, applied: platzwart_core::rename::Applied, cx: &mut Context<Self>) {
        let count = applied.moved.len();
        self.message = Some(match applied.errors.first() {
            None => trn!(count, "{n} item renamed", "{n} items renamed"),
            Some((path, err)) => tr!("Could not rename {path}: {error}", path = path.display(), error = err),
        }
        .into());
        let dirs: Vec<PathBuf> = applied
            .moved
            .iter()
            .flat_map(|(from, to)| [from.parent(), to.parent()])
            .flatten()
            .map(std::path::Path::to_path_buf)
            .collect();
        if count > 0 {
            self.history.push(trn!(count, "Rename {n} item", "Rename {n} items"), undo::Entry::Moved(applied));
        }
        self.rescan_paths(&dirs, cx);
        cx.notify();
    }

    /// Reads these folders again (those that are in the tree).
    fn rescan_paths(&mut self, dirs: &[PathBuf], cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let mut nodes: Vec<NodeId> = {
            let tree = tree.whole();
            dirs.iter().filter_map(|d| d.ancestors().find_map(|a| tree.find_path(a))).collect()
        };
        nodes.sort_unstable();
        nodes.dedup();
        if !nodes.is_empty() {
            self.rescan(&nodes, cx);
        }
    }

    /// Whether typing goes into a text field (address, search, a dialog …):
    /// there Ctrl+Z belongs to the field.
    fn text_field_focused(&self, window: &Window, cx: &App) -> bool {
        let in_lists = self.views.iter().any(|v| v.panel.focus_handle(cx).contains_focused(window, cx))
            || self.folders.focus_handle(cx).contains_focused(window, cx);
        // A name edited in place is a text field inside a list.
        let editing = self.views.iter().any(|v| v.table.read(cx).delegate().is_editing());
        editing || (window.focused(cx).is_some() && !in_lists)
    }

    /// Undoes the last file operation.
    fn undo_last(&mut self, cx: &mut Context<Self>) {
        let Some((label, entry)) = self.history.pop() else {
            self.message = Some(tr!("Nothing to undo").into());
            return cx.notify();
        };
        match undo::reverse(&entry) {
            Ok(dirs) => {
                self.message = Some(tr!("Undone: {action}", action = label).into());
                self.rescan_paths(&dirs, cx);
            }
            Err(err) => self.message = Some(tr!("Could not undo “{action}”: {error}", action = label, error = err).into()),
        }
        cx.notify();
    }

    fn finish_rename(&mut self, node: NodeId, new_name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let path = tree.borrow().path(node);
        if path.file_name().is_some_and(|n| n == new_name) {
            return;
        }
        match shell::rename(&path, new_name) {
            Ok(_) => {
                let new_path = path.with_file_name(new_name.trim());
                self.history.push(tr!("Rename").to_string(), undo::moved(vec![(path.clone(), new_path)]));
                tree.borrow_mut().rename(node, new_name.trim());
                self.message = Some(tr!("Renamed to “{name}”", name = new_name.trim()).into());
                self.tick(cx);
                if node == self.current {
                    self.set_address(node, window, cx);
                }
            }
            Err(err) => self.message = Some(tr!("Could not rename: {error}", error = err).into()),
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
        let (extensions, folders) = search_chips::filters(&self.search_chips);
        let terms = if self.search_expanded {
            self.search_terms.read(cx).values(cx)
        } else {
            vec![self.search_line.read(cx).value().to_string()]
        };
        let options = SearchOptions {
            terms,
            regex: self.flags.regex,
            case_sensitive: self.flags.case_sensitive,
            whole_word: self.flags.whole_word,
            contents: self.flags.contents,
            extensions,
            folders,
        };
        let editor = self.exclusion_editor.read(cx);
        let mut exclusions = editor.exclusions().clone();
        // `&1` among the exclusions: the files on those lists, found in this tree.
        let lists = editor.lists();
        if !lists.is_empty()
            && let Some(tree) = &self.tree
        {
            let tree = tree.borrow();
            exclusions.nodes = std::sync::Arc::new(crate::marks::members(&tree, tree.root(), &lists).into_iter().collect());
        }
        (options, exclusions)
    }

    /// Hide excluded entries everywhere and leave them out of all sizes.
    fn apply_exclusions(&mut self, exclusions: Exclusions, cx: &mut Context<Self>) {
        let active = (!exclusions.is_empty()).then(|| Rc::new(exclusions));
        if active.as_deref() == self.exclusions.as_deref() {
            return;
        }
        self.exclusions = active;
        if let Some(tree) = &self.tree {
            tree.set_exclusions(self.exclusions.as_deref());
        }
        self.tick(cx);
    }

    /// The exclusions changed (also many times a second while the size
    /// slider is dragged). Applying them recounts the whole tree, so updates
    /// come at most every three times their own cost; in between the slider
    /// moves freely, and the last change is always applied.
    fn exclusions_changed(&mut self, cx: &mut Context<Self>) {
        if self.exclusions_pending.is_some() {
            return; // Already waiting; it reads the newest values then.
        }
        let wait = self.exclusions_cost.map_or(Duration::ZERO, |(at, cost)| (cost * 3).saturating_sub(at.elapsed()));
        if wait.is_zero() {
            self.apply_exclusions_now(cx);
            return;
        }
        self.exclusions_pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                this.exclusions_pending = None;
                this.apply_exclusions_now(cx);
            })
            .ok();
        }));
    }

    fn apply_exclusions_now(&mut self, cx: &mut Context<Self>) {
        let started = std::time::Instant::now();
        self.run_search(cx);
        self.exclusions_cost = Some((std::time::Instant::now(), started.elapsed()));
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.pending_search = None;
        let Some(tree) = self.tree.clone() else { return };
        let (options, exclusions) = self.search_options(cx);
        self.apply_exclusions(exclusions.clone(), cx);
        // `&1` in the search: only the files on those lists.
        let lists = search_chips::lists(&self.search_chips);
        let query = match Query::new(&options) {
            Ok(Some(query)) => Some(query),
            Ok(None) if !lists.is_empty() => None,
            Ok(None) => return self.clear_search(cx),
            Err(err) => {
                self.message = Some(tr!("Invalid regular expression: {error}", error = err).into());
                return cx.notify();
            }
        };
        let scope = self.search.as_ref().map_or(self.current, |s| s.scope);
        let scope_name = tree.borrow().display_name(scope).to_string();
        let listed = (!lists.is_empty()).then(|| crate::marks::members(&tree.borrow(), scope, &lists));
        let on_lists = |node: NodeId| listed.as_ref().is_none_or(|l| l.contains(&node));

        // Contents only with terms; chips alone are a matter of names.
        let active = match &query {
            Some(query) if options.contents && query.has_terms() => {
                let files: Vec<_> = search::files_below(&tree.borrow(), scope, &exclusions)
                    .into_iter()
                    .filter(|(node, path)| on_lists(*node) && query.accepts_path(path))
                    .collect();
                let summary =
                    trn!(files.len(), "Searching {n} file in {folder} …", "Searching {n} files in {folder} …", folder = scope_name);
                ActiveSearch { scope, hits: Vec::new(), contents: Some(search::search_contents(files, query, content_memory::cache(cx))), summary, from_details: false }
            }
            Some(query) => {
                let mut hits = search::find_by_name(&tree.borrow(), scope, query, &exclusions, usize::MAX);
                hits.retain(|&h| on_lists(h));
                let summary = trn!(hits.len(), "{n} match in {folder}", "{n} matches in {folder}", folder = scope_name);
                ActiveSearch { scope, hits, contents: None, summary, from_details: false }
            }
            // Only lists: what they hold, but what is left out.
            None => {
                let tree = tree.borrow();
                let mut hits: Vec<NodeId> = listed.iter().flatten().copied().filter(|&n| {
                    let node = tree.node(n);
                    !tree.ancestors_and_self(n).any(|a| tree.node(a).hidden || tree.node(a).removed)
                        && !exclusions.excludes_node(n, tree.name(n), node.is_dir(), node.size)
                }).collect();
                hits.sort_unstable();
                let summary = trn!(hits.len(), "{n} match in {folder}", "{n} matches in {folder}", folder = scope_name);
                ActiveSearch { scope, hits, contents: None, summary, from_details: false }
            }
        };
        self.search = Some(active);
        // Matches are expected as one list: "Flat" goes on for the search
        // (and off again when it is cleared, unless switched by hand).
        if !self.flat {
            self.flat = true;
            self.flat_by_search = true;
        }
        self.apply_search_filter(cx);
    }

    /// Restrict the tree and the lists to the matches (search or a list from
    /// the details panel); the active list shows them flat in "Flat" mode.
    fn apply_search_filter(&mut self, cx: &mut Context<Self>) {
        let (Some(tree), Some(active)) = (self.tree.clone(), &self.search) else { return };
        let visible = Rc::new(search::with_ancestors(&tree.borrow(), &active.hits));
        // What of the matches each folder holds: the tree and the lists show
        // those sizes and counts.
        let matched = Rc::new(search::matched_below(&tree.borrow(), &active.hits));
        self.folders.update(cx, |f, cx| f.set_filter(Some(visible.clone()), Some(matched.clone()), cx));
        let matches = crate::model::Matches { hits: Rc::new(active.hits.iter().copied().collect()), matched: matched.clone() };
        self.treemap.update(cx, |t, cx| t.set_matches(Some(matches.clone()), cx));
        self.details.update(cx, |d, cx| d.set_matches(Some(matches), cx));
        for view in &self.views {
            let (visible, matched) = (visible.clone(), matched.clone());
            view.table.update(cx, |t, cx| {
                t.delegate_mut().set_matched(Some(matched));
                t.delegate_mut().set_filter(Some(visible));
                cx.notify();
            });
        }
        self.refresh_list(self.active, cx);
        cx.notify();
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.pending_search = None;
        if std::mem::take(&mut self.flat_by_search) {
            self.flat = false;
        }
        let current = self.current;
        self.folders.update(cx, |f, cx| f.set_filter(None, None, cx));
        self.treemap.update(cx, |t, cx| t.set_matches(None, cx));
        self.details.update(cx, |d, cx| d.set_matches(None, cx));
        for (ix, view) in self.views.iter().enumerate() {
            let is_active = ix == self.active;
            view.table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_filter(None);
                list.set_matched(None);
                // Other lists that showed matches flat go back to the folder.
                if !is_active && matches!(list.mode(), ListMode::Flat(_)) {
                    list.set_mode(ListMode::Folder(current));
                    t.refresh(cx);
                }
                cx.notify();
            });
        }
        self.refresh_list(self.active, cx);
        cx.notify();
    }

    /// Whether a search, a chip, a list from the details panel or the
    /// exclusions restrict what is shown.
    fn filters_on(&self, cx: &App) -> bool {
        let typed = if self.search_expanded {
            let (terms, typed) = self.search_terms.read(cx).state(cx);
            !terms.is_empty() || !typed.is_empty()
        } else {
            !self.search_line.read(cx).value().is_empty()
        };
        typed || !self.search_chips.is_empty() || self.search.is_some() || self.exclusion_editor.read(cx).is_active()
    }

    /// [Esc]: the search and all filters off, put aside; [Esc] again (with
    /// none set meanwhile) brings them back, the search where it was.
    fn toggle_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filters_on(cx) {
            let (terms, typed) = self.search_terms.read(cx).state(cx);
            let search = self.search.as_ref();
            self.parked = Some(Parked {
                line: self.search_line.read(cx).value().to_string(),
                terms,
                typed,
                chips: std::mem::take(&mut self.search_chips),
                exclusions_on: self.exclusion_editor.read(cx).is_active(),
                scope: search.filter(|s| !s.from_details).map(|s| s.scope),
                details: search.filter(|s| s.from_details).map(|s| (s.scope, s.hits.clone(), s.summary.clone())),
            });
            self.search_line.update(cx, |input, cx| input.set_value("", window, cx));
            self.search_terms.update(cx, |terms, cx| terms.clear(window, cx));
            // Off, but kept as they are.
            self.exclusion_editor.update(cx, |e, cx| e.restore_active(false, cx));
            let (_, exclusions) = self.search_options(cx);
            self.apply_exclusions(exclusions, cx);
            self.clear_search(cx);
            self.message = Some(tr!("Search and filters off – Esc turns them on again").into());
        } else if let Some(parked) = self.parked.take() {
            self.search_line.update(cx, |input, cx| input.set_value(parked.line, window, cx));
            self.search_terms.update(cx, |terms, cx| terms.restore(parked.terms, &parked.typed, window, cx));
            self.search_chips = parked.chips;
            if parked.exclusions_on {
                self.exclusion_editor.update(cx, |e, cx| e.restore_active(true, cx));
            }
            let tree_has = |node: NodeId| self.tree.as_ref().is_some_and(|t| !t.borrow().node(node).removed);
            match parked.details.filter(|(scope, ..)| tree_has(*scope)) {
                Some((scope, hits, summary)) => {
                    self.search = Some(ActiveSearch { scope, hits, contents: None, summary, from_details: true });
                    if !self.flat {
                        self.flat = true;
                        self.flat_by_search = true;
                    }
                    let (_, exclusions) = self.search_options(cx);
                    self.apply_exclusions(exclusions, cx);
                    self.apply_search_filter(cx);
                }
                None => {
                    if let Some(scope) = parked.scope.filter(|&s| tree_has(s)) {
                        self.search = Some(ActiveSearch { scope, hits: Vec::new(), contents: None, summary: String::new(), from_details: false });
                    }
                    // Also the exclusions alone (no search: none runs).
                    self.run_search(cx);
                }
            }
            self.message = Some(tr!("Search and filters on again").into());
        }
        cx.notify();
    }

    fn reset_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_chips.clear();
        self.search_line.update(cx, |i, cx| i.set_value("", window, cx));
        self.search_terms.update(cx, |t, cx| t.clear(window, cx));
        // Emits Changed, which runs the (now empty) search.
        self.exclusion_editor.update(cx, |e, cx| e.clear(window, cx));
    }

    /// Finished words of the search field that are chips (`*.pdf`,
    /// `folder/`, `@code`) leave the text and become chips.
    fn take_chips(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.search_line.read(cx).value().to_string();
        let (chips, rest) = search_chips::take_chips(&text, all);
        if chips.is_empty() {
            return;
        }
        self.put_chips(chips, cx);
        self.search_line.update(cx, |input, cx| input.set_value(rest, window, cx));
    }

    /// Typed chips join the field – switched on, if they are there already.
    fn put_chips(&mut self, chips: Vec<ChipKind>, cx: &mut Context<Self>) {
        if chips.is_empty() {
            return;
        }
        for kind in chips {
            match self.search_chips.iter_mut().find(|c| c.kind == kind) {
                Some(chip) => chip.on = true,
                None => self.search_chips.push(Chip { kind, on: true }),
            }
        }
        cx.notify();
    }

    fn add_chip(&mut self, kind: ChipKind, cx: &mut Context<Self>) {
        self.put_chips(vec![kind], cx);
        self.run_search(cx);
    }

    /// Asks for a name, then saves the switched-on chips as a group of one's
    /// own; in the field, the group's chip takes their place.
    fn ask_group_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Name of the group")));
        let weak = cx.entity().downgrade();
        // Without a name the dialog stays.
        let save = {
            let input = input.clone();
            move |window: &mut Window, cx: &mut App| {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() {
                    return;
                }
                weak.update(cx, |this, cx| this.save_group(&name, cx)).ok();
                window.close_dialog(cx);
            }
        };
        let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::checked(tr!("Save"), Kind::Plain, save)], 1, cx);
        let saved: Vec<String> = self.search_chips.iter().filter(|c| c.on).map(|c| c.kind.label()).collect();
        let saved = saved.join(", ");
        let dialog_input = input.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(tr!("Save as group"))
                .w(px(440.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&dialog_input))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(saved.clone())),
                )
                .choices(&choices, window, cx)
        });
        window.focus(&input.focus_handle(cx), cx);
    }

    fn save_group(&mut self, name: &str, cx: &mut Context<Self>) {
        let on: Vec<ChipKind> = self.search_chips.iter().filter(|c| c.on).map(|c| c.kind.clone()).collect();
        let Some(group) = search_chips::save_group(name, &on) else { return };
        let at = self.search_chips.iter().position(|c| c.on).unwrap_or(0);
        self.search_chips.retain(|c| !c.on && c.kind != group);
        self.search_chips.insert(at.min(self.search_chips.len()), Chip { kind: group, on: true });
        self.run_search(cx);
        cx.notify();
    }

    /// The group dialog saved: chips of groups that are gone leave the
    /// search field; the search runs again with what the others hold now.
    fn groups_changed(&mut self, cx: &mut Context<Self>) {
        let names: Vec<String> = search_chips::own_groups().into_iter().map(|g| g.name).collect();
        self.search_chips.retain(|c| !matches!(&c.kind, ChipKind::Own(name) if !names.contains(name)));
        // Groups among the exclusions leave out what they hold now.
        self.exclusion_editor.update(cx, |e, cx| e.groups_changed(cx));
        self.run_search(cx);
        cx.notify();
    }

    /// The dialog for one's own search groups.
    fn manage_groups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        crate::group_dialog::open(
            window,
            cx,
            Rc::new(move |_, cx| {
                weak.update(cx, |this, cx| this.groups_changed(cx)).ok();
            }),
        );
    }

    fn toggle_chip(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(chip) = self.search_chips.get_mut(ix) {
            chip.on = !chip.on;
            self.run_search(cx);
            cx.notify();
        }
    }

    fn remove_chip(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.search_chips.len() {
            self.search_chips.remove(ix);
            self.run_search(cx);
            cx.notify();
        }
    }

    fn toggle_flag(&mut self, flag: fn(&mut SearchFlags) -> &mut bool, cx: &mut Context<Self>) {
        let value = flag(&mut self.flags);
        *value = !*value;
        if self.search.is_some() || !self.search_line.read(cx).value().trim().is_empty() {
            self.run_search(cx);
        }
        cx.notify();
    }

    /// A list pasted into the search line (on lines of their own or between
    /// tabs) opens the search terms, one term per part – the single line
    /// would glue them together. Spaces alone stay: the line is one term.
    fn paste_into_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !text.trim().contains(['\n', '\r', '\t']) || search_chips::pasted_parts(text, false).len() < 2 {
            return false;
        }
        if !self.search_expanded {
            self.toggle_expanded(window, cx);
        }
        self.search_terms.update(cx, |terms, cx| terms.paste(text, cx))
    }

    fn toggle_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_expanded = !self.search_expanded;
        if self.search_expanded {
            // The single line's text goes over to the terms.
            let line = self.search_line.read(cx).value().to_string();
            self.search_terms.update(cx, |t, cx| {
                t.take_over(&line, window, cx);
                t.focus(window, cx);
            });
            self.search_line.update(cx, |t, cx| t.set_value("", window, cx));
        } else {
            let first = self.search_terms.read(cx).first(cx);
            self.search_line.update(cx, |t, cx| t.set_value(first, window, cx));
        }
        cx.notify();
    }

    /// Details or tiles, in the active Files panel: remembered for its folder.
    fn set_tiles(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(table) = self.table().cloned() {
            table.update(cx, |t, cx| {
                t.delegate_mut().choose_tiles(on);
                cx.notify();
            });
        }
        self.refresh_views(cx);
    }

    /// Whether the active Files panel shows tiles.
    fn shows_tiles(&self, cx: &App) -> bool {
        self.table().is_some_and(|t| t.read(cx).delegate().shows_tiles())
    }

    fn refresh_views(&mut self, cx: &mut Context<Self>) {
        for view in &self.views {
            view.panel.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Entries dragged past the window's edge, the left button held: Windows'
    /// own drag and drop takes over, so they can be dropped in Explorer, on
    /// the desktop or in any program (gpui does this itself on macOS).
    /// Dropped back on the window, they arrive as files from outside.
    fn drag_past_edge(&mut self, event: &DragMoveEvent<DragEntries>, window: &mut Window, cx: &mut Context<Self>) {
        let mouse = &event.event;
        if mouse.pressed_button != Some(MouseButton::Left) || Bounds::new(Point::default(), window.viewport_size()).contains(&mouse.position)
        {
            return;
        }
        let paths: Vec<PathBuf> = event.drag(cx).paths.iter().map(|(path, _)| path.clone()).collect();
        if paths.is_empty() {
            return;
        }
        cx.stop_active_drag(window);
        let handle = explorer_menu::window_handle(window);
        // Windows' drag runs a message loop of its own until the button is
        // let go: not inside this update, or the window's messages (painting,
        // dropping back on it) could not get through meanwhile.
        cx.spawn(async move |_, _| system_drag(&paths, handle)).detach();
    }

    fn toggle_grouping(&mut self, cx: &mut Context<Self>) {
        if let Some(table) = self.table().cloned() {
            table.update(cx, |t, cx| {
                let grouped = !t.delegate().is_grouped();
                t.delegate_mut().choose_grouped(grouped);
                t.refresh(cx);
                cx.notify();
            });
        }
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
        let nodes: Vec<NodeId> = targets.to_vec();
        let form = cx.new(|cx| ArchiveForm::new(entries, total, &exclusions, tree.clone(), nodes, window, cx));
        let weak = cx.entity().downgrade();
        // With something missing or wrong the dialog stays and says what.
        let compress = {
            let form = form.clone();
            move |window: &mut Window, cx: &mut App| match form.read(cx).spec(cx) {
                Ok((spec, exclusions, encryption)) => {
                    weak.update(cx, |this, cx| this.start_archive(spec, exclusions, encryption, cx)).ok();
                    window.close_dialog(cx);
                }
                Err(err) => form.update(cx, |f, cx| f.set_error(err, cx)),
            }
        };
        let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::checked(tr!("Compress"), Kind::Plain, compress)], 1, cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog.title(tr!("Compress to archive")).w(px(620.)).child(form.clone()).choices(&choices, window, cx)
        });
    }

    fn start_archive(
        &mut self,
        spec: ArchiveSpec,
        exclusions: Exclusions,
        encryption: Option<platzwart_archive::gpg::Encryption>,
        cx: &mut Context<Self>,
    ) {
        let progress = Arc::new(ArchiveProgress::new());
        let output = spec.output.clone();
        let work = cx.background_executor().spawn({
            let progress = progress.clone();
            async move {
                let encryption = encryption.zip(crate::crypto::gpg());
                archive_dialog::pack(&spec, exclusions, encryption, &progress)
            }
        });
        let task = cx.spawn({
            let output = output.clone();
            async move |this, cx| {
                let (result, sealed) = work.await;
                this.update(cx, |this, cx| this.finish_archive(&output, result, sealed, cx)).ok();
            }
        });
        self.archive_jobs.push(ArchiveJob { output, extracting: None, progress, _task: task });
        cx.notify();
    }

    /// Unpacks the archives among `targets` next to them, or each into a new
    /// folder named after it (with a free name).
    fn extract_archives(&mut self, targets: &[NodeId], into_folder: bool, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let archives: Vec<PathBuf> = targets
            .iter()
            .map(|&n| tree.borrow().path(n))
            .filter(|p| platzwart_archive::ExtractKind::of(p).is_some())
            .collect();
        for archive in archives {
            let Some(dir) = archive.parent().map(PathBuf::from) else { continue };
            let dest = if into_folder { dir.join(free_name(&dir, &platzwart_archive::ExtractKind::stem(&archive))) } else { dir };
            let progress = Arc::new(ArchiveProgress::new());
            let work = cx.background_executor().spawn({
                let (progress, archive, dest) = (progress.clone(), archive.clone(), dest.clone());
                async move { platzwart_archive::extract(&archive, &dest, &progress) }
            });
            let task = cx.spawn({
                let (archive, dest) = (archive.clone(), dest.clone());
                async move |this, cx| {
                    let result = work.await;
                    this.update(cx, |this, cx| this.finish_extract(&archive, &dest, into_folder, result, cx)).ok();
                }
            });
            self.archive_jobs.push(ArchiveJob { output: dest, extracting: Some(archive), progress, _task: task });
        }
        cx.notify();
    }

    fn finish_extract(
        &mut self,
        archive: &std::path::Path,
        dest: &std::path::Path,
        into_folder: bool,
        result: Result<platzwart_archive::Extracted, platzwart_archive::ArchiveError>,
        cx: &mut Context<Self>,
    ) {
        self.archive_jobs.retain(|job| job.extracting.as_deref() != Some(archive));
        let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.message = Some(match result {
            Ok(done) => {
                let mut text = trn!(
                    done.files,
                    "{name} extracted: {n} file, {size}",
                    "{name} extracted: {n} files, {size}",
                    name = name,
                    size = format::bytes(done.bytes)
                );
                if !done.skipped.is_empty() {
                    text.push_str(" · ");
                    text.push_str(&trn!(
                        done.skipped.len(),
                        "{n} skipped (exists already, link or unsafe path)",
                        "{n} skipped (exist already, links or unsafe paths)"
                    ));
                }
                if !done.created.is_empty() {
                    self.history.push(tr!("Extract {name}", name = name), undo::Entry::Created(done.created.clone()));
                }
                // The new folder is what one wants to see next.
                if into_folder {
                    self.pending_select = Some(dest.to_path_buf());
                }
                text
            }
            Err(platzwart_archive::ArchiveError::Cancelled) => tr!("{name}: cancelled", name = name),
            Err(err) => format!("{name}: {err}"),
        }
        .into());
        let parent = if into_folder { dest.parent() } else { Some(dest) };
        let folder = self.tree.as_ref().and_then(|t| parent.and_then(|p| t.whole().find_path(p)));
        if let Some(folder) = folder {
            self.rescan(&[folder], cx);
        }
        cx.notify();
    }

    fn finish_archive(
        &mut self,
        output: &std::path::Path,
        result: Result<platzwart_archive::Summary, platzwart_archive::ArchiveError>,
        sealed: Option<Result<PathBuf, String>>,
        cx: &mut Context<Self>,
    ) {
        self.archive_jobs.retain(|job| job.output != output);
        let name = match &sealed {
            Some(Ok(sealed)) => sealed.file_name(),
            _ => output.file_name(),
        }
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
        self.message = Some(match result {
            Ok(summary) => {
                let mut text = trn!(
                    summary.files,
                    "{name} created: {n} file, {size_in} → {size_out}",
                    "{name} created: {n} files, {size_in} → {size_out}",
                    name = name,
                    size_in = format::bytes(summary.bytes_in),
                    size_out = format::bytes(summary.bytes_out)
                );
                if !summary.skipped.is_empty() {
                    text.push_str(" · ");
                    text.push_str(&trn!(summary.skipped.len(), "{n} skipped", "{n} skipped"));
                }
                match &sealed {
                    Some(Ok(_)) => {
                        text.push_str(" · ");
                        text.push_str(tr!("encrypted"));
                    }
                    Some(Err(err)) => {
                        text.push_str(" · ");
                        text.push_str(&tr!("not encrypted: {error}", error = err));
                    }
                    None => {}
                }
                text
            }
            Err(platzwart_archive::ArchiveError::Cancelled) => tr!("{name}: cancelled", name = name),
            Err(err) => format!("{name}: {err}"),
        }
        .into());
        // Show the new archive in its folder.
        let folder = self.tree.as_ref().and_then(|t| output.parent().and_then(|p| t.whole().find_path(p)));
        if let Some(folder) = folder {
            self.rescan(&[folder], cx);
        }
        cx.notify();
    }

    /// Asks for the password (of the file, or of the secret key it is for)
    /// and decrypts the file next to it.
    fn decrypt(&mut self, sealed: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gpg) = crate::crypto::gpg() else { return };
        let name = sealed.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let weak = cx.entity().downgrade();
        crate::crypto::ask_password(
            tr!("Decrypt {name}", name = name),
            tr!("The password the file was encrypted with – or the one of your key it is for.").to_string(),
            window,
            cx,
            Rc::new(move |password, _, cx| {
                let sealed = sealed.clone();
                weak.update(cx, |this, cx| {
                    let plain = crate::crypto::decrypted_path(&sealed);
                    let work = cx.background_executor().spawn({
                        let (sealed, plain) = (sealed.clone(), plain.clone());
                        async move { gpg.decrypt(&sealed, &plain, &password) }
                    });
                    this.message = Some(tr!("Decrypting …").into());
                    cx.spawn(async move |this, cx| {
                        let result = work.await;
                        this.update(cx, |this, cx| {
                            let shown = plain.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            this.message = Some(match result {
                                Ok(()) => tr!("Decrypted: {name}", name = shown),
                                Err(err) => {
                                    let _ = std::fs::remove_file(&plain);
                                    tr!("Not decrypted: {error}", error = err)
                                }
                            }
                            .into());
                            let folder = this.tree.as_ref().and_then(|t| plain.parent().and_then(|p| t.whole().find_path(p)));
                            if let Some(folder) = folder {
                                this.rescan(&[folder], cx);
                            }
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                    cx.notify();
                })
                .ok();
            }),
        );
    }

    fn cancel_archives(&mut self, cx: &mut Context<Self>) {
        for job in &self.archive_jobs {
            job.progress.cancel();
        }
        cx.notify();
    }

    // --- new folders and files -------------------------------------------------

    /// Ask for a name (prefilled with a free one) and create the entry in the
    /// folder shown; it is selected once the folder has been read again.
    fn new_entry(&mut self, kind: NewKind, window: &mut Window, cx: &mut Context<Self>) {
        self.new_entry_in(kind, self.current, window, cx);
    }

    /// Asks for a name, then creates the folder or file in `folder`.
    fn new_entry_in(&mut self, kind: NewKind, folder: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if folder == tree.borrow().root() {
            self.message = Some(tr!("Open a folder first to create something in it").into());
            return cx.notify();
        }
        let dir = tree.borrow().path(folder);
        let name = free_name(&dir, kind.default_name());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
        // Select the name without the extension, like Explorer.
        let stem_len = name.rfind('.').filter(|_| kind != NewKind::Folder).unwrap_or(name.len());
        input.update(cx, |i, cx| i.set_selected_range(0..stem_len, cx));

        let weak = cx.entity().downgrade();
        let create = {
            let input = input.clone();
            move |_: &mut Window, cx: &mut App| {
                let name = input.read(cx).value().trim().to_string();
                weak.update(cx, |this, cx| this.create_entry(kind, folder, &dir, &name, cx)).ok();
            }
        };
        let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::new(tr!("Create"), Kind::Plain, create)], 1, cx);
        let dialog_input = input.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog.title(kind.title()).w(px(440.)).child(Input::new(&dialog_input)).choices(&choices, window, cx)
        });
        window.focus(&input.focus_handle(cx), cx);
    }

    fn create_entry(&mut self, kind: NewKind, folder: NodeId, dir: &std::path::Path, name: &str, cx: &mut Context<Self>) {
        if name.is_empty() || name.contains(['/', '\\']) {
            self.message = Some(tr!("Invalid name").into());
            return cx.notify();
        }
        let path = dir.join(name);
        let result = match kind {
            NewKind::Folder => std::fs::create_dir(&path),
            _ => std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .and_then(|mut file| std::io::Write::write_all(&mut file, kind.content())),
        };
        match result {
            Ok(()) => {
                self.message = Some(tr!("Created: {path}", path = path.display()).into());
                self.history.push(tr!("New").to_string(), undo::Entry::Created(vec![path.clone()]));
                self.pending_select = Some(path);
                self.rescan(&[folder], cx);
            }
            Err(err) => self.message = Some(tr!("Could not create: {error}", error = err).into()),
        }
        cx.notify();
    }

    fn render_new_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        Button::new("new")
            .ghost()
            .icon(Icon::new(IconName::Plus))
            .label(tr!("New"))
            .dropdown_caret(true)
            .tooltip(tr!("Create new (Ctrl+Shift+N: folder, Ctrl+Alt+N: text document)"))
            .dropdown_menu(move |menu, _, _| {
                NewKind::ALL.iter().fold(menu, |menu, &kind| {
                    let weak = weak.clone();
                    menu.item(PopupMenuItem::new(kind.menu_label()).on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.new_entry(kind, window, cx)).ok();
                    }))
                })
            })
            .into_any_element()
    }

    // --- address bar -------------------------------------------------------------

    /// A breadcrumb while the field is not focused; the path as text (to
    /// copy, paste or type) with a list of places while it is.
    fn render_address(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.address.focus_handle(cx).is_focused(window);
        let theme = cx.theme().clone();
        let Some(tree) = self.tree.clone() else { return div().flex_1().into_any_element() };
        // An icon in front, for the kind of place shown, as in Explorer.
        let place_icon = Icon::new(crate::model::icon_for(&tree.borrow(), self.current, false))
            .small()
            .text_color(theme.muted_foreground);
        let min_width = zoom::scaled(200., cx);

        if !focused {
            let weak = cx.entity().downgrade();
            let chain: Vec<NodeId> = {
                let tree = tree.borrow();
                let mut chain: Vec<NodeId> = tree.ancestors_and_self(self.current).collect::<Vec<_>>().into_iter().rev().collect();
                // The network stands beside "This PC", as in Explorer.
                if chain.get(1).is_some_and(|&n| Some(n) == tree.network()) {
                    chain.remove(0);
                }
                chain
            };
            let mut crumbs = h_flex().gap_0p5().min_w(px(0.)).overflow_hidden();
            for &node in &chain {
                let name = crate::model::display_name(&tree.borrow(), node).to_string();
                crumbs = crumbs
                    .child(
                        div()
                            .id(("crumb", node as usize))
                            .px_1()
                            .rounded_sm()
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.list_hover))
                            .child(name)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| this.open_folder(node, Origin::Other, window, cx))),
                    )
                    .child(subfolder_chevron(node, tree.clone(), weak.clone()));
            }
            // A click beside the crumbs switches to the text field.
            return field_frame(false, cx)
                .id("breadcrumb")
                .flex_1()
                .min_w(min_width)
                .px(px(10.))
                .gap_1()
                .text_sm()
                .cursor_text()
                .child(place_icon)
                .child(crumbs)
                .child(div().flex_1().h_full())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        let address = this.address.clone();
                        window.focus(&address.focus_handle(cx), cx);
                        address.update(cx, |i, cx| i.select_all(window, cx));
                        cx.notify();
                    }),
                )
                .into_any_element();
        }

        // Places to jump to: the user folder first, then the known folders and drives.
        let mut places: Vec<(String, PathBuf, IconName)> = Vec::new();
        if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
            let home = PathBuf::from(home);
            let name = home.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            places.push((tr!("User folder ({name})", name = name), home, IconName::House));
        }
        places.extend(crate::favorites::known_folders().into_iter().map(|(label, path)| (label, path, IconName::Folder)));
        places.extend(self.drives.iter().filter(|d| d.scanned()).map(|d| (d.label.clone(), d.root.clone(), IconName::HardDrive)));
        if tree.borrow().network().is_some() {
            places.push((tr!("Network").to_string(), PathBuf::from(platzwart_core::network::NETWORK), IconName::Network));
        }

        let list = places.into_iter().enumerate().map(|(ix, (label, path, icon))| {
            h_flex()
                .id(("place", ix))
                .gap_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .child(Icon::new(icon).small().text_color(theme.muted_foreground))
                .child(div().flex_1().child(label))
                .child(div().text_xs().text_color(theme.muted_foreground).child(path.display().to_string()))
                // On mouse down, before the field loses focus and the list closes.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.go_to_path(&path, window, cx);
                        window.blur(cx);
                    }),
                )
        });
        let card = deferred(
            v_flex()
                .id("address-places")
                .absolute()
                .top(zoom::scaled(36., cx))
                .left_0()
                .w(zoom::scaled(560., cx))
                .p_1()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .text_color(theme.popover_foreground)
                .text_sm()
                .shadow_lg()
                .occlude()
                .children(list),
        )
        .with_priority(1);
        div()
            .relative()
            .flex_1()
            .min_w(min_width)
            .child(field_frame(true, cx).child(Input::new(&self.address).appearance(false).prefix(place_icon)))
            .child(card)
            .into_any_element()
    }

    fn go_to_path(&mut self, path: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.tree.as_ref().and_then(|t| t.borrow().find_path(path));
        match found {
            Some(node) => self.open_folder(node, Origin::Other, window, cx),
            None if let Some(unc) = UncPath::parse(&path.to_string_lossy()) => self.go_to_network(unc, cx),
            None => {
                self.message = Some(tr!("“{path}” not found (not scanned yet?)", path = path.display()).into());
                cx.notify();
            }
        }
    }

    // --- settings ------------------------------------------------------------------

    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The press on the gear that closed the card (outside it) must not open it again.
        if self.settings_closed_at.take().is_some_and(|at| at.elapsed() < Duration::from_millis(400)) {
            return;
        }
        self.settings_open = !self.settings_open;
        let _ = window;
        cx.notify();
    }

    fn add_file_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current;
        let ix = self.new_view(window, cx);
        self.views[ix].table.update(cx, |t, cx| {
            t.delegate_mut().set_mode(ListMode::Folder(current));
            cx.notify();
        });
    }

    /// The gear: a small card with the panels to show, and the zoom.
    /// Details or large tiles, and with tiles their size.
    fn render_view_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = tiles::view();
        let tiled = self.shows_tiles(cx);
        // Ctrl + wheel over the tiles changes the size too: the slider follows.
        if let SliderValue::Single(share) = self.tile_slider.read(cx).value()
            && (share - view.share).abs() >= 0.5
        {
            self.tile_slider.update(cx, |s, cx| s.set_value(view.share, window, cx));
        }
        h_flex()
            .gap_0p5()
            .child(
                Button::new("view-details")
                    .ghost()
                    .icon(Icon::new(IconName::LayoutList))
                    .tooltip(tr!("Details"))
                    .selected(!tiled)
                    .on_click(cx.listener(|this, _, _, cx| this.set_tiles(false, cx))),
            )
            .child(
                Button::new("view-tiles")
                    .ghost()
                    .icon(Icon::new(IconName::Images))
                    .tooltip(tr!("Large tiles with previews – Ctrl + mouse wheel changes their size"))
                    .selected(tiled)
                    .on_click(cx.listener(|this, _, _, cx| this.set_tiles(true, cx))),
            )
            .when(tiled, |this| this.child(div().w(zoom::scaled(90., cx)).child(Slider::new(&self.tile_slider))))
            .into_any_element()
    }

    /// The language: the system's, or one chosen (from the next start on).
    fn render_language_choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let chosen = i18n::chosen();
        let current = i18n::language();
        let name_of = |code: &str| i18n::LANGUAGE_NAMES.iter().find(|(c, _)| *c == code).map_or(code.to_string(), |(_, n)| n.to_string());
        let label = match chosen {
            Some(code) => name_of(code),
            None => tr!("System ({language})", language = name_of(i18n::system_language())),
        };
        // Takes effect at the next start: then offer that start.
        let wanted = chosen.unwrap_or_else(i18n::system_language);
        let pending = wanted != current;
        let weak = cx.entity().downgrade();
        let menu = Button::new("language")
            .small()
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let chosen = i18n::chosen();
                let weak_system = weak.clone();
                let menu = menu.item(
                    PopupMenuItem::new(tr!("Like the system")).checked(chosen.is_none()).on_click(move |_, _, cx| {
                        i18n::set_chosen(None);
                        weak_system.update(cx, |_, cx| cx.notify()).ok();
                    }),
                );
                i18n::LANGUAGE_NAMES.iter().fold(menu.separator(), |menu, &(code, name)| {
                    let weak = weak.clone();
                    menu.item(PopupMenuItem::new(name).checked(chosen == Some(code)).on_click(move |_, _, cx| {
                        i18n::set_chosen(Some(code));
                        weak.update(cx, |_, cx| cx.notify()).ok();
                    }))
                })
            });
        v_flex()
            .gap_1()
            .child(h_flex().child(menu))
            .when(pending, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().text_xs().text_color(theme.muted_foreground).child(tr!("Takes effect when Platzwart starts again.")))
                        .child(Button::new("restart").xsmall().primary().label(tr!("Restart now")).on_click(|_, _, cx| {
                            if let Ok(exe) = std::env::current_exe()
                                && std::process::Command::new(exe).arg(crate::single_instance::RESTARTED).spawn().is_ok()
                            {
                                cx.quit();
                            }
                        })),
                )
            })
            .into_any_element()
    }

    fn render_settings(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let button = Button::new("settings")
            .ghost()
            .icon(Icon::new(IconName::Settings))
            .tooltip(tr!("Settings"))
            .selected(self.settings_open)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_settings(window, cx)));
        let card = self.settings_open.then(|| {
            let heading = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
            let cache_mb = content_memory::size_mb(cx);
            let cache_line = content_memory::status_line(self.last_content_search, cx);
            deferred(
                v_flex()
                    .id("settings-card")
                    .absolute()
                    .top(zoom::scaled(40., cx))
                    .right_0()
                    .w(zoom::scaled(300., cx))
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .text_sm()
                    .shadow_lg()
                    .occlude()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            this.toggle_settings(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    // A click anywhere else closes the card (but not a click on the
                    // gear itself, which toggles it).
                    .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        if this.settings_open {
                            this.settings_open = false;
                            this.settings_closed_at = Some(std::time::Instant::now());
                            cx.notify();
                        }
                    }))
                    .child(heading(tr!("Language")))
                    .child(self.render_language_choice(cx))
                    .when(default_explorer::SUPPORTED, |this| {
                        this.child(div().h(px(4.))).child(heading(tr!("System"))).child(
                            Checkbox::new("default-explorer")
                                .label(tr!("Open folders with Platzwart instead of Explorer"))
                                .checked(default_explorer::is_enabled())
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    if let Err(err) = default_explorer::set_enabled(*checked, tr!("Open in Platzwart")) {
                                        this.message = Some(err.into());
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    // Newer Windows 11 starts Explorer on Win+E past the entry above.
                    .when(crate::win_e::SUPPORTED, |this| {
                        this.child(
                            Checkbox::new("win-e-helper")
                                .label(tr!("Win+E opens Platzwart (small helper, starts at sign-in)"))
                                .checked(crate::win_e::is_enabled())
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.message = match crate::win_e::set_enabled(*checked) {
                                        Ok(true) if *checked => {
                                            Some(tr!("Win+E reaches Platzwart once Explorer restarts – sign out and in again.").into())
                                        }
                                        Ok(true) => {
                                            Some(tr!("Win+E opens Explorer again once Explorer restarts – sign out and in again.").into())
                                        }
                                        Ok(false) => None,
                                        Err(err) => Some(err.into()),
                                    };
                                    cx.notify();
                                })),
                        )
                    })
                    .child(div().h(px(4.)))
                    .child(heading(tr!("Content search: keep file contents in memory (compressed)")))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Slider::new(&self.cache_slider)))
                            .child(div().w(px(56.)).text_right().child(content_memory::size_label(cache_mb)))
                            .child(Button::new("cache-clear").xsmall().label(tr!("Empty")).on_click(cx.listener(|_, _, _, cx| {
                                content_memory::cache(cx).clear();
                                cx.notify();
                            }))),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(cache_line))
                    .child(div().h(px(4.)))
                    .child(heading(tr!("Preview: read files up to")))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Slider::new(&self.preview_slider)))
                            .child(div().w(px(56.)).text_right().child(crate::preview_limit::label(crate::preview_limit::mb(cx)))),
                    )
                    // Which Platzwart this is (CHANGELOG.md tells what it
                    // brought), and the overview of what it can do.
                    .child(
                        h_flex()
                            .id("settings-version")
                            .mt_1()
                            .pt_2()
                            .justify_between()
                            .items_center()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("Platzwart {}", crate::version::VERSION))
                            .child(
                                Button::new("settings-overview")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::Info))
                                    .label(tr!("What Platzwart can do"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.settings_open = false;
                                        crate::overview::open(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .with_priority(1)
        });
        div().relative().child(button).children(card).into_any_element()
    }

    // --- docks -------------------------------------------------------------------

    /// A dock whose last panel was closed or dragged away folds up; one that
    /// gets a panel opens again (keeping its size).
    fn tidy_docks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.update(cx, |area, cx| {
            for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom] {
                if !area.has_dock(placement) {
                    continue;
                }
                let empty = area.is_empty(placement, cx);
                if empty == area.is_dock_open(placement) {
                    area.toggle_dock(placement, window, cx);
                }
            }
        });
    }

    // --- layout ----------------------------------------------------------------

    /// Which panels are open and how big the docks are, as shown now.
    fn current_layout(&self, cx: &App) -> Layout {
        let dock = self.dock.read(cx);
        let size = |p: DockPlacement| dock.has_dock(p).then(|| dock.dock_size(p)).flatten().map(|s| s.as_f32());
        let right_split = dock
            .layout(DockPlacement::Right)
            .and_then(|tree| match tree.root().kind() {
                PaneRef::Split { sizes, .. } => sizes.iter().map(|s| s.map(|s| s.as_f32())).collect::<Option<Vec<f32>>>(),
                PaneRef::Tabs { .. } => None,
            })
            .unwrap_or_default();
        Layout {
            left: size(DockPlacement::Left),
            right: size(DockPlacement::Right),
            bottom: size(DockPlacement::Bottom),
            folders: self.panel_open(PanelKind::Folders, cx),
            treemap: self.panel_open(PanelKind::Treemap, cx),
            details: self.panel_open(PanelKind::Details, cx),
            preview: self.panel_open(PanelKind::Preview, cx),
            console: self.panel_open(PanelKind::Console, cx),
            right_split,
        }
    }

    /// Writes the layout when it changed (checked on every tick).
    fn save_layout(&mut self, cx: &App) {
        let layout = self.current_layout(cx);
        let text = layout.to_text();
        if text != self.layout_saved {
            layout.save();
            self.layout_saved = text;
        }
    }

    /// Back to the layout of the last run (at startup).
    fn restore_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = Layout::load() else { return };
        for (kind, open) in [
            (PanelKind::Folders, layout.folders),
            (PanelKind::Treemap, layout.treemap),
            (PanelKind::Details, layout.details),
            (PanelKind::Preview, layout.preview),
            (PanelKind::Console, layout.console),
        ] {
            if open != self.panel_open(kind, cx) {
                self.set_panel_open(kind, open, window, cx);
            }
        }
        self.dock.update(cx, |area, cx| {
            for (placement, size) in
                [(DockPlacement::Left, layout.left), (DockPlacement::Right, layout.right), (DockPlacement::Bottom, layout.bottom)]
            {
                if let Some(size) = size
                    && area.has_dock(placement)
                {
                    area.set_dock_size(placement, px(size), window, cx);
                }
            }
            let split = area.layout(DockPlacement::Right).and_then(|tree| match tree.root().kind() {
                PaneRef::Split { children, .. } if children.len() == layout.right_split.len() => Some(tree.root().id()),
                _ => None,
            });
            if let Some(node) = split {
                area.set_split_sizes(node, layout.right_split.iter().map(|&s| px(s)).collect(), window, cx);
            }
        });
        self.layout_saved = layout.to_text();
    }

    // --- panels ----------------------------------------------------------------

    fn panel_id(&self, kind: PanelKind) -> PanelId {
        match kind {
            PanelKind::Folders => PanelId::from(self.folders.entity_id()),
            PanelKind::Treemap => PanelId::from(self.treemap.entity_id()),
            PanelKind::Details => PanelId::from(self.details.entity_id()),
            PanelKind::Preview => PanelId::from(self.preview.entity_id()),
            PanelKind::Console => PanelId::from(self.console.entity_id()),
        }
    }

    fn panel_open(&self, kind: PanelKind, cx: &App) -> bool {
        self.dock.read(cx).panel(self.panel_id(kind)).is_some()
    }

    fn set_panel_open(&mut self, kind: PanelKind, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_open(kind, cx) == open {
            return;
        }
        let (folders, treemap, details, preview, console) =
            (self.folders.clone(), self.treemap.clone(), self.details.clone(), self.preview.clone(), self.console.clone());
        self.dock.update(cx, |area, cx| match (kind, open) {
            (PanelKind::Folders, false) => area.remove_panel(folders, window, cx),
            (PanelKind::Treemap, false) => area.remove_panel(treemap, window, cx),
            (PanelKind::Details, false) => area.remove_panel(details, window, cx),
            (PanelKind::Preview, false) => area.remove_panel(preview, window, cx),
            (PanelKind::Console, false) => area.remove_panel(console, window, cx),
            (PanelKind::Folders, true) => area.add_panel_view(panel_handle(folders), DockPlacement::Left, None, window, cx),
            (PanelKind::Treemap, true) => area.add_panel_view(panel_handle(treemap), DockPlacement::Right, None, window, cx),
            (PanelKind::Details, true) => area.add_panel_view(panel_handle(details), DockPlacement::Right, None, window, cx),
            (PanelKind::Preview, true) => area.add_panel_view(panel_handle(preview), DockPlacement::Right, None, window, cx),
            (PanelKind::Console, true) => area.add_panel_view(panel_handle(console), DockPlacement::Bottom, None, window, cx),
        });
        self.tidy_docks(window, cx);
        // A preview opened shows the selection right away.
        if kind == PanelKind::Preview && open {
            self.update_details(cx);
        }
        // A console opened without one running starts one in the folder shown.
        if kind == PanelKind::Console && open && !self.console.read(cx).has_sessions() {
            let dir = self.current_folder_path().unwrap_or_default();
            self.console.update(cx, |c, cx| c.open_at(dir, window, cx));
        }
        cx.notify();
    }

    // --- rendering -----------------------------------------------------------

    fn scan_status(&self, tree: &TreeView, cx: &App) -> String {
        let index = self.index.read(cx);
        let root = tree.node(tree.root());
        let drives = trn!(index.scanned_drives(), "{n} drive", "{n} drives");
        let totals = format!(
            "{} · {} · {}",
            format::bytes(root.size),
            trn!(root.files, "{n} file", "{n} files"),
            trn!(root.dirs, "{n} folder", "{n} folders")
        );
        let mut status = match (index.scanning(), index.scanned()) {
            (Some(elapsed), _) => tr!(
                "Scanning {drives} … {totals} · {time}",
                drives = drives,
                totals = totals,
                time = format::seconds(elapsed)
            ),
            (None, Some((time, true))) => {
                tr!("Scan cancelled after {time} · {totals}", time = format::seconds(time), totals = totals)
            }
            (None, Some((time, false))) => {
                tr!("{drives} scanned in {time} · {totals}", drives = drives, time = format::seconds(time), totals = totals)
            }
            (None, None) => totals,
        };
        if tree.errors() > 0 {
            status.push_str(" · ");
            status.push_str(&trn!(tree.errors(), "{n} unreadable", "{n} unreadable"));
        }
        status
    }

    /// Left part of the status bar, like the classic Explorer: item count and
    /// size, or what is selected.
    fn selection_status(&self, tree: &TreeView, cx: &App) -> String {
        let Some(table) = self.table() else { return String::new() };
        let list = table.read(cx).delegate();
        if list.is_this_pc() {
            return trn!(self.drives.len(), "{n} drive", "{n} drives");
        }
        let size_of = |nodes: &mut dyn Iterator<Item = NodeId>| nodes.map(|n| tree.node(n).size).sum::<u64>();
        let selection = list.selection();
        let items = trn!(
            list.len(),
            "{n} item ({size})",
            "{n} items ({size})",
            size = format::bytes(size_of(&mut list.entries().iter().copied()))
        );
        if selection.is_empty() {
            items
        } else {
            trn!(
                selection.len(),
                "{items} · {n} selected ({size})",
                "{items} · {n} selected ({size})",
                items = items,
                size = format::bytes(size_of(&mut selection.iter().copied()))
            )
        }
    }

    /// The search field: the arrow to expand (outside the text field, so it
    /// works while the field is disabled by the expanded search), a list
    /// from the details panel, the chips (expanded: with the terms there),
    /// the text, a magnifier. The options are in the expanded search.
    fn render_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.search_line.focus_handle(cx).is_focused(window);
        let muted = cx.theme().muted_foreground;
        let expand = Button::new("expand")
            .xsmall()
            .ghost()
            .icon(Icon::new(if self.search_expanded { IconName::ChevronUp } else { IconName::ChevronDown }))
            .tooltip(if self.search_expanded {
                tr!("Collapse")
            } else {
                tr!("Multiple search terms, options, exclusions and file size")
            })
            .selected(self.search_expanded || self.exclusions.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_expanded(window, cx)));
        // The built-in × empties the field (and so ends the search).
        let this = cx.entity().downgrade();
        let field = Input::new(&self.search_line).appearance(false).cleanable(true).disabled(self.search_expanded).on_paste(
            move |item, window, cx| {
                item.text().is_some_and(|text| this.update(cx, |this, cx| this.paste_into_search(&text, window, cx)).unwrap_or(false))
            },
        );

        // Expanded, the chips are in the search terms below.
        let chips: Vec<AnyElement> = if self.search_expanded {
            Vec::new()
        } else {
            self.search_chips.iter().enumerate().map(|(ix, chip)| self.render_chip(ix, chip, cx)).collect()
        };
        let restriction = self.render_restriction(cx);
        let types = self.render_groups_info(cx);
        let field_empty = self.search_line.read(cx).value().is_empty();
        let wide = !chips.is_empty() || restriction.is_some();

        let frame = field_frame(focused, cx)
            .relative()
            .w(zoom::scaled(if wide { 560. } else { 440. }, cx))
            .pl_1()
            .pr_2()
            .gap_1()
            // Backspace in the empty field takes the last chip back, then
            // the list from the details panel.
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key != "backspace" || !field_empty {
                    return;
                }
                if !this.search_chips.is_empty() {
                    let last = this.search_chips.len() - 1;
                    this.remove_chip(last, cx);
                    cx.stop_propagation();
                } else if this.search.as_ref().is_some_and(|s| s.from_details) {
                    this.clear_search(cx);
                    cx.stop_propagation();
                }
            }))
            .child(expand)
            .children(restriction)
            .children(chips)
            .child(div().flex_1().min_w(px(60.)).child(field))
            .child(types)
            .child(Icon::new(IconName::Search).small().text_color(muted))
            .child(self.search_help.clone());
        // Up, Down, Enter, Tab and Escape reach the list below first.
        chip_help::keys(frame, &self.search_help).into_any_element()
    }

    /// A list from the details panel (the files of a type …) filters like a
    /// search: shown in the search field as a chip, a click on it ends it.
    fn render_restriction(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let summary: SharedString = self.search.as_ref().filter(|s| s.from_details)?.summary.clone().into();
        let (color, muted) = (cx.theme().primary, cx.theme().muted_foreground);
        let tip = summary.clone();
        let chip = h_flex()
            .id("restriction-chip")
            .debug_selector(|| "restriction-chip".into())
            .flex_shrink_1()
            .min_w(px(60.))
            .max_w(zoom::scaled(280., cx))
            .gap_1()
            .pl_1()
            .pr_0p5()
            .rounded_md()
            .border_1()
            .border_color(color.opacity(0.45))
            .bg(color.opacity(0.12))
            .text_xs()
            .cursor_pointer()
            .tooltip(move |window, cx| {
                let text = format!("{tip}\n{}", tr!("Click to remove the filter"));
                gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| this.clear_search(cx)))
            .child(Icon::new(IconName::Funnel).xsmall().text_color(color))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(summary))
            .child(div().flex_shrink_0().px_0p5().text_color(muted).child("×"));
        Some(chip.into_any_element())
    }

    /// The info button: all search groups with their codes (typed as
    /// `@code`) and what they hold – a click adds one to the search –, and
    /// saving and managing one's own.
    fn render_groups_info(&self, cx: &mut Context<Self>) -> AnyElement {
        let trigger = Button::new("group-info")
            .xsmall()
            .ghost()
            .icon(Icon::new(IconName::Info))
            .tooltip(tr!("File types, your own search groups and file lists – or type *.pdf, folder/, @group or &list"));
        let weak = cx.entity().downgrade();
        Popover::new("search-groups")
            .anchor(Anchor::TopRight)
            .trigger(trigger)
            .content(move |_, _, cx| {
                let Some(app) = weak.upgrade() else { return div().into_any_element() };
                let popover = cx.entity().downgrade();
                let can_save = app.read(cx).search_chips.iter().any(|c| c.on);
                let theme = cx.theme().clone();
                let muted = theme.muted_foreground;
                let mono = if cfg!(target_os = "macos") { "Menlo" } else { "Consolas" };
                let heading = |text: &'static str| div().pt_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(text);
                let row = |ix: usize, group: ChipKind| {
                    let (app, popover) = (app.downgrade(), popover.clone());
                    let color = chip_help::Look::of(&group).color();
                    h_flex()
                        .id(("group-info", ix))
                        .gap_2()
                        .px_1()
                        .rounded_md()
                        .text_xs()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover))
                        .child(div().w(px(84.)).flex_shrink_0().overflow_hidden().text_ellipsis().font_family(mono).text_color(color).child(group.label()))
                        .child(div().w(px(110.)).flex_shrink_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(group.name()))
                        .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(muted).child(group.holds()))
                        .on_click(move |_, window, cx| {
                            app.update(cx, |this, cx| this.add_chip(group.clone(), cx)).ok();
                            popover.update(cx, |p, cx| p.dismiss(window, cx)).ok();
                        })
                };
                let (types, own): (Vec<ChipKind>, Vec<ChipKind>) =
                    chip_help::all_groups().into_iter().partition(|g| matches!(g, ChipKind::Group(_)));
                let first_own = types.len();
                let own_rows: Vec<AnyElement> = if own.is_empty() {
                    vec![div().px_1().text_xs().text_color(muted).child(tr!("None yet – switch on chips, then “Save as group …”")).into_any_element()]
                } else {
                    own.into_iter().enumerate().map(|(ix, g)| row(first_own + ix, g).into_any_element()).collect()
                };
                let first_list = first_own + own_rows.len();
                let lists = crate::marks::known_lists();
                let list_rows: Vec<AnyElement> = if lists.is_empty() {
                    vec![div().px_1().text_xs().text_color(muted).child(tr!("None yet – mark files with [^] or [1] … [9], then &1 finds them")).into_any_element()]
                } else {
                    lists.into_iter().enumerate().map(|(ix, name)| row(first_list + ix, ChipKind::List(name)).into_any_element()).collect()
                };
                let (save_app, save_popover) = (app.downgrade(), popover.clone());
                let (manage_app, manage_popover) = (app.downgrade(), popover.clone());
                v_flex()
                    .w(zoom::scaled(460., cx))
                    .gap_0p5()
                    .child(div().px_1().text_xs().text_color(muted).child(tr!(
                        "Type a code (@code, &1) into the search field or the exclusions – or click one to add it to the search."
                    )))
                    .child(heading(tr!("File types")))
                    .children(types.into_iter().enumerate().map(|(ix, g)| row(ix, g)))
                    .child(heading(tr!("Your groups")))
                    .children(own_rows)
                    // The file lists: files marked with [^], [1] … (see `marks`).
                    .child(heading(tr!("File lists")))
                    .children(list_rows)
                    .child(
                        h_flex()
                            .mt_1()
                            .gap_1()
                            .pt_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .child(
                                Button::new("groups-save")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::Plus))
                                    .label(tr!("Save as group …"))
                                    .disabled(!can_save)
                                    .on_click(move |_, window, cx| {
                                        save_popover.update(cx, |p, cx| p.dismiss(window, cx)).ok();
                                        save_app.update(cx, |this, cx| this.ask_group_name(window, cx)).ok();
                                    }),
                            )
                            .child(
                                Button::new("groups-manage")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::Settings))
                                    .label(tr!("Manage groups …"))
                                    .on_click(move |_, window, cx| {
                                        manage_popover.update(cx, |p, cx| p.dismiss(window, cx)).ok();
                                        manage_app.update(cx, |this, cx| this.manage_groups(window, cx)).ok();
                                    }),
                            ),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    /// A chip in the search field: a click switches it off (and on), × removes it.
    fn render_chip(&self, ix: usize, chip: &Chip, cx: &mut Context<Self>) -> AnyElement {
        let (color, icon) = match chip.kind {
            ChipKind::Extension(_) => (hsla(0.08, 0.85, 0.5, 1.), IconName::FileText),
            ChipKind::Folder(_) => (hsla(0.58, 0.65, 0.5, 1.), IconName::Folder),
            ChipKind::Group(_) => (hsla(0.78, 0.55, 0.55, 1.), IconName::FileType),
            ChipKind::Own(_) => (hsla(0.38, 0.55, 0.42, 1.), IconName::Star),
            ChipKind::List(_) => (chip_help::Look::List.color(), chip_help::Look::List.icon()),
        };
        let muted = cx.theme().muted_foreground;
        let (on, explain) = (chip.on, chip.kind.explain());
        h_flex()
            .id(("search-chip", ix))
            .flex_shrink_0()
            .gap_1()
            .pl_1()
            .pr_0p5()
            .rounded_md()
            .border_1()
            .text_xs()
            .cursor_pointer()
            .map(|this| {
                if on {
                    this.border_color(color.opacity(0.45)).bg(color.opacity(0.12))
                } else {
                    this.border_color(muted.opacity(0.3)).text_color(muted).line_through()
                }
            })
            .tooltip(move |window, cx| {
                let state = if on { tr!("On – click to switch off") } else { tr!("Off – click to switch on") };
                gpui_kit::component::tooltip::Tooltip::new(format!("{explain}
{state}")).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_chip(ix, cx)))
            .child(Icon::new(icon).xsmall().text_color(if on { color } else { muted }))
            .child(chip.kind.label())
            .child(
                div()
                    .id(("search-chip-remove", ix))
                    .px_0p5()
                    .text_color(muted)
                    .hover(|s| s.text_color(color))
                    .child("×")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.remove_chip(ix, cx);
                    })),
            )
            .into_any_element()
    }

    /// Expanded search: a card below the toolbar that pushes the panels
    /// down and stays until it is folded in again. The search terms are a
    /// field of chips like the exclusions beside them, the options below.
    fn render_search_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // The search field's chips are shown with the terms.
        let chips = self.search_chips.clone();
        self.search_terms.update(cx, |t, cx| t.set_chips(&chips, cx));
        let theme = cx.theme().clone();
        let flags = self.flags;
        let option = |id: &'static str, icon: IconName, text: &'static str, on: bool| {
            // Outlined, so they read as buttons; switched on they are filled.
            Button::new(id).xsmall().outline().icon(Icon::new(icon)).label(text).selected(on)
        };
        let options = h_flex()
            .flex_wrap()
            .gap_1()
            .child(option("regex", IconName::Regex, tr!("Regular expression"), flags.regex).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.regex, cx))))
            .child(option("case", IconName::CaseSensitive, tr!("Match case"), flags.case_sensitive).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.case_sensitive, cx))))
            .child(option("word", IconName::WholeWord, tr!("Whole words only"), flags.whole_word).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.whole_word, cx))))
            .child(option("contents", IconName::FileText, tr!("Search file contents"), flags.contents).on_click(cx.listener(|this, _, _, cx| this.toggle_flag(|f| &mut f.contents, cx))))
;
        div()
            .px_2()
            .pb_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .items_stretch()
                    .gap_4()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .shadow_sm()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(260.))
                            .gap_3()
                            .child(self.search_terms.clone())
                            .child(options),
                    )
                    .child(div().flex_1().min_w(px(360.)).child(self.exclusion_editor.clone())),
            )
            .into_any_element()
    }

    /// The two rows on top, laid out like Windows Explorer: navigation,
    /// address and search; below them the commands.
    fn render_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let scan_button = if self.index.read(cx).scanning().is_some() {
            Button::new("scan")
                .ghost()
                .icon(Icon::new(IconName::CircleStop))
                .tooltip(tr!("Cancel scan"))
                .on_click(cx.listener(|this, _, _, cx| this.cancel_scan(cx)))
        } else {
            Button::new("scan")
                .ghost()
                .icon(Icon::new(IconName::RefreshCw))
                .tooltip(tr!("Scan again"))
                .on_click(cx.listener(|this, _, _, cx| this.start_scan(cx)))
        };
        let nav = |id: &'static str, icon: IconName, tooltip: &'static str, enabled: bool| {
            Button::new(id).ghost().icon(Icon::new(icon)).tooltip(tooltip).disabled(!enabled)
        };
        let has_parent = self.parent_of(self.current).is_some();
        let address = self.render_address(window, cx);
        let search = self.render_search(window, cx);
        let commands = self.render_command_bar(window, cx);
        let theme = cx.theme();

        let top = h_flex()
            .px_2()
            .pt_2()
            .pb_1()
            .gap_1()
            .child(
                nav("back", IconName::ArrowLeft, tr!("Back (Alt+←)"), !self.back.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.go_history(false, window, cx))),
            )
            .child(
                nav("forward", IconName::ArrowRight, tr!("Forward (Alt+→)"), !self.forward.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.go_history(true, window, cx))),
            )
            .child(
                nav("up", IconName::ArrowUp, tr!("Parent folder (Alt+↑)"), has_parent)
                    .on_click(cx.listener(|this, _, window, cx| this.go_up(window, cx))),
            )
            .child(scan_button)
            .child(div().w_2())
            .child(address)
            .child(search);

        v_flex()
            .when(!self.search_expanded, |this| this.border_b_1())
            .border_color(theme.border)
            .child(top)
            .child(commands)
            .into_any_element()
    }

    /// The command bar: "New", the clipboard and file commands on the
    /// selection, sorting, the view, more, and the details panel.
    fn render_command_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        let first = selection.first().copied();

        let current = self.current;
        let in_folder = self.tree.as_ref().is_some_and(|t| current != t.borrow().root());
        let border = cx.theme().border;
        let separator_height = zoom::scaled(20., cx);
        let separator = move || div().w(px(1.)).h(separator_height).mx_1().bg(border);

        let command = |id: &'static str, icon: IconName, tooltip: &'static str, cmd: Command, target: Option<NodeId>| {
            Button::new(id)
                .ghost()
                .icon(Icon::new(icon))
                .tooltip(tooltip)
                .disabled(target.is_none())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(node) = target {
                        this.run_command(cmd, node, window, cx);
                    }
                }))
        };
        let cut = command("cut", IconName::Scissors, tr!("Cut (Ctrl+X)"), Command::Cut, first);
        let copy = command("copy", IconName::Copy, tr!("Copy (Ctrl+C)"), Command::Copy, first);
        let paste = command("paste", IconName::ClipboardPaste, tr!("Paste (Ctrl+V)"), Command::Paste, in_folder.then_some(current));
        let rename = command("rename", IconName::TextCursorInput, tr!("Rename (F2)"), Command::Rename, first);
        let delete = command("delete", IconName::Trash, tr!("Move to Recycle Bin (Del) – Shift+Del deletes for good"), Command::Trash, first);
        let undo_label = self.history.last_label().map(|label| tr!("Undo: {action} (Ctrl+Z)", action = label));
        let undo_button = Button::new("undo")
            .ghost()
            .icon(Icon::new(IconName::Undo2))
            .tooltip(undo_label.clone().unwrap_or_else(|| tr!("Nothing to undo").to_string()))
            .disabled(undo_label.is_none())
            .on_click(cx.listener(|this, _, _, cx| this.undo_last(cx)));

        let table = self.table().cloned();
        let sort = Button::new("sort")
            .ghost()
            .icon(Icon::new(IconName::ArrowDownUp))
            .label(tr!("Sort"))
            .dropdown_caret(true)
            .disabled(table.is_none())
            .dropdown_menu(move |menu, _, cx| {
                let Some(table) = table.clone() else { return menu };
                let (choices, descending) = {
                    let list = table.read(cx).delegate();
                    (list.sort_choices(), list.is_descending())
                };
                let menu = choices.into_iter().fold(menu, |menu, (title, on)| {
                    let table = table.clone();
                    menu.item(PopupMenuItem::new(title).checked(on).on_click(move |_, _, cx| {
                        table.update(cx, |t, cx| {
                            t.delegate_mut().sort_by_title(title);
                            t.delegate().remember_sort();
                            t.refresh(cx);
                            cx.notify();
                        });
                    }))
                });
                [(tr!("Ascending"), false), (tr!("Descending"), true)].into_iter().fold(menu.separator(), |menu, (label, down)| {
                    let table = table.clone();
                    menu.item(PopupMenuItem::new(label).checked(descending == down).on_click(move |_, _, cx| {
                        table.update(cx, |t, cx| {
                            t.delegate_mut().set_descending(down);
                            t.delegate().remember_sort();
                            t.refresh(cx);
                            cx.notify();
                        });
                    }))
                })
            });

        let grouped = self.table().is_some_and(|t| t.read(cx).delegate().is_grouped());
        let tiled = self.shows_tiles(cx);
        let panels = PanelKind::ALL.map(|kind| (kind, self.panel_open(kind, cx)));
        // The network has a section where it is in the tree (Windows).
        let network = self.tree.as_ref().is_some_and(|tree| tree.borrow().network().is_some());
        let sections: Vec<_> = Section::VISITS
            .into_iter()
            .filter(|&section| section != Section::Network || network)
            .map(|section| (section, self.folders.read(cx).shows(section)))
            .collect();
        let folders = self.folders.clone();
        let view = Button::new("view")
            .ghost()
            .icon(Icon::new(IconName::LayoutList))
            .label(tr!("View"))
            .dropdown_caret(true)
            .dropdown_menu({
                let weak = weak.clone();
                move |menu, window, cx| {
                    let (w1, w2) = (weak.clone(), weak.clone());
                    let percent = (zoom::factor(cx) * 100.0).round() as u32;
                    let zoom_menu = move |menu: gpui_kit::component::menu::PopupMenu, _: &mut Window, _: &mut Context<gpui_kit::component::menu::PopupMenu>| {
                        ZOOM_STEPS.iter().fold(menu, |menu, &step| {
                            let label = if step == 100 { tr!("{percent} % (normal)", percent = step) } else { format!("{step} %") };
                            menu.item(PopupMenuItem::new(label).checked(step == percent).on_click(move |_, window, cx| {
                                zoom::set(step as f32 / 100.0, window, cx)
                            }))
                        })
                    };
                    let menu = menu
                        .item(PopupMenuItem::new(tr!("Details")).icon(IconName::LayoutList).checked(!tiled).on_click(move |_, _, cx| {
                            w1.update(cx, |this, cx| this.set_tiles(false, cx)).ok();
                        }))
                        .item(PopupMenuItem::new(tr!("Large tiles")).icon(IconName::Images).checked(tiled).on_click(move |_, _, cx| {
                            w2.update(cx, |this, cx| this.set_tiles(true, cx)).ok();
                        }))
                        .separator();
                    let w = weak.clone();
                    let menu = menu
                        .item(PopupMenuItem::new(tr!("Group by date modified")).checked(grouped).on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| this.toggle_grouping(cx)).ok();
                        }))
                        .item(PopupMenuItem::new(tr!("Separator lines")).checked(lines::enabled(cx)).on_click(|_, window, cx| {
                            lines::set(!lines::enabled(cx), cx);
                            window.refresh();
                        }))
                        .separator();
                    let chosen = appearance::design(cx);
                    let menu = appearance::Design::ALL.into_iter().fold(menu, |menu, design| {
                        menu.item(PopupMenuItem::new(tr!("Theme: {name}", name = design.label())).checked(chosen == design).on_click(
                            move |_, window, cx| appearance::set(design, window, cx),
                        ))
                    })
                    .submenu(tr!("Zoom: {percent} % – also Ctrl + mouse wheel", percent = percent), window, cx, zoom_menu)
                    .separator();
                    let menu = panels.iter().fold(menu, |menu, &(kind, open)| {
                        let w = weak.clone();
                        menu.item(PopupMenuItem::new(kind.label()).checked(open).on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| this.set_panel_open(kind, !open, window, cx)).ok();
                        }))
                    });
                    // The sections of visited folders in the tree.
                    let menu = sections.iter().fold(menu.separator(), |menu, &(section, shown)| {
                        let folders = folders.clone();
                        menu.item(PopupMenuItem::new(section.label()).checked(shown).on_click(move |_, _, cx| {
                            folders.update(cx, |f, cx| f.set_shown(section, !shown, cx));
                        }))
                    });
                    let w = weak.clone();
                    menu.item(PopupMenuItem::new(tr!("Another Files panel")).on_click(move |_, window, cx| {
                        w.update(cx, |this, cx| this.add_file_view(window, cx)).ok();
                    }))
                }
            });

        // "…": what applies to the selection, or else to the folder shown.
        let target = first.or(in_folder.then_some(current));
        let more = Button::new("more")
            .ghost()
            .icon(Icon::new(IconName::Ellipsis))
            .tooltip(tr!("More commands"))
            .disabled(target.is_none())
            .dropdown_menu({
                let weak = weak.clone();
                move |menu, _, _| {
                    let Some(node) = target else { return menu };
                    let item = |label: &'static str, cmd: Command| {
                        let weak = weak.clone();
                        PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            weak.update(cx, |this, cx| this.run_command(cmd, node, window, cx)).ok();
                        })
                    };
                    let menu = menu
                        .item(item(tr!("Compress to archive…"), Command::Archive))
                        .item(item(tr!("Copy as path"), Command::CopyPath))
                        .item(item(shell::reveal_label(), Command::Reveal))
                        .separator()
                        .item(item(tr!("Rescan"), Command::Rescan));
                    if shell::HAS_PROPERTIES { menu.separator().item(item(tr!("Properties"), Command::Properties)) } else { menu }
                }
            });

        // The rename panel: open with the selection, or close it.
        let rename_open = self.dock.read(cx).panel(PanelId::from(self.rename.entity_id())).is_some();
        let rename_many = Button::new("rename-many")
            .ghost()
            .icon(Icon::new(IconName::ReplaceAll))
            .label(tr!("Rename"))
            .tooltip(tr!("Rename many"))
            .selected(rename_open)
            .on_click(cx.listener(move |this, _, window, cx| {
                if rename_open {
                    this.close_rename_panel(window, cx);
                } else {
                    let selection = this.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
                    this.open_rename_panel(&selection, window, cx);
                }
            }));
        // Views next to "Details", with short names.
        let treemap_open = self.panel_open(PanelKind::Treemap, cx);
        let treemap = Button::new("treemap")
            .ghost()
            .icon(Icon::new(IconName::LayoutGrid))
            .label(PanelKind::Treemap.label())
            .selected(treemap_open)
            .on_click(cx.listener(move |this, _, window, cx| this.set_panel_open(PanelKind::Treemap, !treemap_open, window, cx)));
        let groups = Button::new("groups")
            .ghost()
            .icon(Icon::new(IconName::CalendarDays))
            .label(tr!("Groups"))
            .tooltip(tr!("Group by date: today, yesterday, last week …"))
            .selected(grouped)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_grouping(cx)));
        let flat = Button::new("flat")
            .ghost()
            .icon(Icon::new(IconName::List))
            .label(tr!("Flat"))
            .tooltip(tr!("All files below the folder in one list (while searching: all matches below it)"))
            .selected(self.flat)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_flat(cx)));
        let console_open = self.panel_open(PanelKind::Console, cx);
        let console = Button::new("console")
            .ghost()
            .icon(Icon::new(IconName::SquareTerminal))
            .label(PanelKind::Console.label())
            .tooltip(tr!("A shell in the folder shown: PowerShell, Command Prompt and more"))
            .selected(console_open)
            .on_click(cx.listener(move |this, _, window, cx| this.set_panel_open(PanelKind::Console, !console_open, window, cx)));
        let preview_open = self.panel_open(PanelKind::Preview, cx);
        let preview = Button::new("preview")
            .ghost()
            .icon(Icon::new(IconName::Eye))
            .label(PanelKind::Preview.label())
            .tooltip(tr!("The selected file: text and code, images, documents"))
            .selected(preview_open)
            .on_click(cx.listener(move |this, _, window, cx| this.set_panel_open(PanelKind::Preview, !preview_open, window, cx)));
        let details_open = self.panel_open(PanelKind::Details, cx);
        let details = Button::new("details")
            .ghost()
            .icon(Icon::new(IconName::PanelRight))
            .label(PanelKind::Details.label())
            .selected(details_open)
            .on_click(cx.listener(move |this, _, window, cx| this.set_panel_open(PanelKind::Details, !details_open, window, cx)));

        h_flex()
            .px_2()
            .pb_1p5()
            .gap_0p5()
            .child(self.render_new_button(cx))
            .child(separator())
            .child(cut)
            .child(copy)
            .child(paste)
            .child(rename)
            .child(delete)
            .child(undo_button)
            .child(separator())
            .child(crate::clipboard_view::field(&self.clipboard, cx))
            .child(separator())
            .child(sort)
            .child(view)
            .child(self.render_view_switch(window, cx))
            .child(separator())
            .child(more)
            // The room left over: too little, and the panel buttons go.
            .child(div().flex_1().debug_selector(|| "command-bar-room".into()).child({
                let fit = self.panel_buttons.clone();
                canvas(
                    move |bounds, window, _| {
                        if fit.fit(bounds.size.width) {
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .size_full()
            }))
            .child(flat)
            .child(rename_many)
            .child(groups)
            .when(!self.panel_buttons.hidden.get(), |bar| {
                let fit = self.panel_buttons.clone();
                bar.child(
                    h_flex()
                        .relative()
                        .gap_0p5()
                        .debug_selector(|| "panel-buttons".into())
                        .child(treemap)
                        .child(details)
                        .child(preview)
                        .child(console)
                        .child(canvas(move |bounds, _, _| fit.width.set(bounds.size.width), |_, _, _, _| {}).absolute().size_full()),
                )
            })
            .child(self.render_settings(window, cx))
            .into_any_element()
    }
}

/// What the window says while it looks for `path` in the network.
fn looking_for(path: &std::path::Path) -> SharedString {
    tr!("Looking for “{path}” …", path = path.display()).into()
}

/// Whether `path` lies in the network: a UNC path, or on a network drive.
/// It may not answer for long: no watching, no checks on this thread.
fn in_network(path: &std::path::Path, drives: &[DriveInfo]) -> bool {
    UncPath::parse(&path.to_string_lossy()).is_some()
        || drives.iter().any(|d| d.kind == browse::DriveKind::Network && path.starts_with(&d.root))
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

impl Render for Platzwart {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The preview in full screen: nothing else is drawn – no click, no key
        // can reach the panels, the lists or the search field below.
        if self.preview.read(cx).is_fullscreen() {
            return div().size_full().child(self.preview.clone()).into_any_element();
        }
        // The settings card lies over the right dock: the native preview hides.
        let covered = self.settings_open;
        self.preview.update(cx, |p, _| p.set_covered(covered));
        // The folder from the command line, now that it is scanned. (Handed
        // over, it is where the way back goes on from: not one step of it.)
        if let Some(node) = self.open_soon.take() {
            cx.defer_in(window, move |this, window, cx| {
                let is_dir = this.tree.as_ref().is_some_and(|t| t.borrow().node(node).is_dir());
                let origin = if this.arriving.is_some() { Origin::History } else { Origin::Other };
                if is_dir {
                    this.open_folder(node, origin, window, cx);
                } else if let Some(parent) = this.parent_of(node) {
                    this.open_folder(parent, origin, window, cx);
                    this.select_in_list(node, cx);
                }
            });
        }
        let theme = cx.theme().clone();
        let (selection, scan) = match &self.tree {
            Some(tree) => {
                let tree = tree.borrow();
                (self.selection_status(&tree, cx), self.scan_status(&tree, cx))
            }
            None => (String::new(), String::new()),
        };
        // A list from the details panel is a filter that can be removed here.
        let restriction = self.search.as_ref().filter(|s| s.from_details).map(|s| s.summary.clone());
        let middle = match (&self.search, &self.message) {
            (Some(active), _) if active.from_details => String::new(),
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
        let archive = self.archive_jobs.first().map(|job| (job.status(), job.fraction()));
        let last_content_search = self.last_content_search;
        let exclusions_note = self.exclusions.as_ref().map(|_| tr!("Exclusions active"));

        let toolbar = self.render_toolbar(window, cx);
        let search_card = self.search_expanded.then(|| self.render_search_card(cx));
        let status_bar = h_flex()
            .px_3()
            .py_1()
            .gap_4()
            .border_t_1()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(div().flex_shrink_0().child(selection))
            .children(exclusions_note.map(|note| {
                div()
                    .id("exclusions-note")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_color(theme.warning)
                    .child(format!("{note} ×"))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr!("Click to turn the exclusions off")).build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.exclusion_editor.update(cx, |e, cx| e.set_active(false, cx));
                    }))
            }))
            .children(restriction.map(|summary| {
                div()
                    .id("restriction")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_color(theme.primary)
                    .child(format!("{summary} ×"))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr!("Click to remove the filter")).build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.clear_search(cx)))
            }))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(middle))
            .children(archive.map(|(status, fraction)| {
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .text_color(theme.foreground)
                    // A bar for the progress, next to the text.
                    .child(
                        div()
                            .w(zoom::scaled(160., cx))
                            .h(px(6.))
                            .rounded_sm()
                            .bg(theme.muted)
                            .child(div().h_full().rounded_sm().bg(theme.primary).w(relative(fraction))),
                    )
                    .child(status)
                    .child(Button::new("archive-stop").xsmall().label(tr!("Cancel")).on_click(cx.listener(|this, _, _, cx| this.cancel_archives(cx))))
            }))
            // The scan summary hides in the tooltip of an info icon; while a scan
            // runs, a short note of it stays visible.
            .children(self.index.read(cx).scanning().map(|elapsed| {
                div().flex_shrink_0().child(tr!("Scanning … {time}", time = format::seconds(elapsed)))
            }))
            .child(
                div()
                    .id("scan-info")
                    .flex_shrink_0()
                    .child(Icon::new(IconName::Info).small())
                    // The cache line is read when the tooltip opens, so it is current.
                    .tooltip(move |window, cx| {
                        let text = format!("{scan}
{}", content_memory::status_line(last_content_search, cx));
                        gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
                    }),
            );

        v_flex()
            .size_full()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                // The console gets every key (F5, Ctrl+Z, Alt+arrows mean something there).
                if this.console_focused(window, cx) {
                    return;
                }
                let k = &event.keystroke;
                let ctrl = k.modifiers.control || k.modifiers.platform;
                // F5 reads the folder shown again (on "This PC": everything).
                // Ctrl+Z undoes the last file operation – unless a text field has
                // the focus, where it undoes typing.
                if ctrl && k.key == "z" && !k.modifiers.shift && !this.text_field_focused(window, cx) {
                    this.undo_last(cx);
                    cx.stop_propagation();
                    return;
                }
                if k.key == "f5" && !ctrl {
                    let current = this.current;
                    if this.tree.as_ref().is_some_and(|t| current == t.borrow().root()) {
                        this.start_scan(cx);
                    } else {
                        this.rescan(&[current], cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                if k.modifiers.alt && !ctrl && matches!(k.key.as_str(), "left" | "right" | "up") {
                    match k.key.as_str() {
                        "left" => this.go_history(false, window, cx),
                        "right" => this.go_history(true, window, cx),
                        _ => this.go_up(window, cx),
                    }
                    cx.stop_propagation();
                    return;
                }
                if ctrl && k.key == "n" && k.modifiers.shift {
                    this.new_entry(NewKind::Folder, window, cx);
                    cx.stop_propagation();
                } else if ctrl && k.key == "n" && k.modifiers.alt {
                    this.new_entry(NewKind::Text, window, cx);
                    cx.stop_propagation();
                } else if ctrl && k.key == "n" {
                    // Like Explorer: another window, on the same folder.
                    this.open_new_window(window, cx);
                    cx.stop_propagation();
                }
            }))
            // [Esc] no one else took (a name edited, full screen, a menu …):
            // the search and filters off, and on again – not while renaming
            // many, where Esc belongs to its fields.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if k.key == "escape" && !k.modifiers.modified() && !this.rename.focus_handle(cx).contains_focused(window, cx) {
                    this.toggle_filters(window, cx);
                    cx.stop_propagation();
                }
            }))
            // The back and forward buttons of the mouse.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.go_history(false, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.go_history(true, window, cx)),
            )
            .when(cfg!(windows), |this| {
                this.on_drag_move::<DragEntries>(cx.listener(|this, event: &DragMoveEvent<DragEntries>, window, cx| {
                    this.drag_past_edge(event, window, cx)
                }))
            })
            .bg(theme.background)
            .text_color(theme.foreground)
            // First, so its capture listener sees Ctrl + wheel before any list.
            .child(zoom::wheel_listener())
            .child(toolbar)
            .children(search_card)
            .when(self.clipboard.read(cx).expanded(), |this| this.child(self.clipboard.clone()))
            .child(div().flex_1().min_h(px(0.)).child(self.dock.clone()))
            .child(status_bar)
            // The menu about a context menu entry, above everything.
            .child(crate::menu_custom::overlay(window))
            .into_any_element()
    }
}


/// `name`, or `name (2)`, `name (3)` … whichever does not exist in `dir`.
fn free_name(dir: &std::path::Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    (2..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|candidate| !dir.join(candidate).exists())
        .unwrap_or_else(|| name.to_string())
}

/// Hands `paths` to Windows' drag and drop until they are dropped (in tests
/// only noted down, see `DRAGGED_OUT`).
fn system_drag(paths: &[PathBuf], window: isize) {
    #[cfg(not(test))]
    {
        // What fails, the drag simply doesn't start: nothing to undo.
        let _ = platzwart_shell::drag_out(paths, window);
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

#[cfg(test)]
mod tests {
    use super::leaves;

    /// A list from the details panel ends where its folder is left: above
    /// it or beside it, not below it.
    #[test]
    fn leaving_a_folder() {
        let root = std::env::temp_dir().join(format!("platzwart-leaves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("fotos/2024")).unwrap();
        std::fs::create_dir_all(root.join("musik")).unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let at = |path: &str| tree.find_path(&root.join(path)).unwrap();
        let (top, fotos) = (tree.node(tree.root()).first_child, at("fotos"));
        assert!(!leaves(&tree.view(platzwart_core::ALL), fotos, fotos), "the folder itself");
        assert!(!leaves(&tree.view(platzwart_core::ALL), fotos, at("fotos/2024")), "a folder inside");
        assert!(leaves(&tree.view(platzwart_core::ALL), fotos, top), "the parent");
        assert!(leaves(&tree.view(platzwart_core::ALL), fotos, tree.root()), "This PC");
        assert!(leaves(&tree.view(platzwart_core::ALL), fotos, at("musik")), "a sibling");
    }
}

/// The whole app in a window never shown, on `tree` instead of the drives.
#[cfg(test)]
fn app_in_window(cx: &mut gpui_kit::TestAppContext, tree: platzwart_core::FsTree) -> (Entity<Platzwart>, gpui_kit::VisualTestContext) {
    let mut app = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| {
            let mut platzwart = Platzwart::new(window, cx);
            platzwart.use_tree(tree, window, cx);
            platzwart
        });
        app = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let cx = gpui_kit::VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    (app.expect("the app"), cx)
}

#[cfg(test)]
mod esc_tests {
    use super::{Origin, app_in_window};
    use crate::search_chips::{Chip, ChipKind};
    use gpui_kit::{Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};

    /// [Esc] puts the search, its chips and the exclusions aside – the
    /// list shows the folder again – and [Esc] again brings them back, the
    /// search where it ran. While a file is dragged, [Esc] only calls the
    /// drag off (the whole app in a window never shown, on a folder of its
    /// own instead of the drives).
    #[gpui_kit::test]
    fn esc_puts_the_filters_aside_and_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-esc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for file in ["fotos/strand.jpg", "fotos/notiz.txt", "musik/lied.mp3"] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let fotos = tree.find_path(&root.join("fotos")).unwrap();
        let strand = tree.find_path(&root.join("fotos/strand.jpg")).unwrap();
        let (app, mut cx) = app_in_window(cx, tree);
        let cx = &mut cx;

        // In "fotos": "strand", pictures only, the exclusions on.
        app.update_in(cx, |app, window, cx| {
            app.open_folder(fotos, Origin::Other, window, cx);
            app.search_line.update(cx, |input, cx| input.set_value("strand", window, cx));
            app.search_chips.push(Chip { kind: ChipKind::parse("*.jpg").expect("a chip"), on: true });
            app.exclusion_editor.update(cx, |e, cx| e.restore_active(true, cx));
            app.run_search(cx);
            window.focus(&app.views[app.active].panel.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        let state = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| {
                let search = app.search.as_ref().map(|s| (s.scope, s.hits.contains(&strand)));
                let line = app.search_line.read(cx).value().to_string();
                (search, line, app.search_chips.len(), app.exclusion_editor.read(cx).is_active(), app.flat)
            })
        };
        assert_eq!(state(cx), (Some((fotos, true)), "strand".into(), 1, true, true), "searched, flat");

        // While dragging, [Esc] only calls the drag off.
        let name = cx.debug_bounds("name-0").expect("the first name drawn");
        cx.simulate_mouse_down(name.center(), MouseButton::Left, Modifiers::none());
        for step in 1..=3 {
            cx.simulate_mouse_move(name.center() + point(px(0.), px(8. * step as f32)), Some(MouseButton::Left), Modifiers::none());
        }
        cx.run_until_parked();
        assert!(cx.update(|_, cx| cx.has_active_drag()), "dragging");
        cx.simulate_keystrokes("escape");
        assert!(!cx.update(|_, cx| cx.has_active_drag()), "[Esc] ended the drag");
        assert_eq!(state(cx), (Some((fotos, true)), "strand".into(), 1, true, true), "the search stays");
        cx.simulate_mouse_up(name.center() + point(px(0.), px(24.)), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        cx.simulate_keystrokes("escape");
        assert_eq!(state(cx), (None, String::new(), 0, false, false), "all off");
        assert!(app.read_with(cx, |app, _| app.message.is_some()), "told how they come back");

        cx.simulate_keystrokes("escape");
        assert_eq!(state(cx), (Some((fotos, true)), "strand".into(), 1, true, true), "all back");

        // And off again, from the search field; with nothing on and
        // nothing aside, Esc does nothing.
        app.update_in(cx, |app, window, cx| window.focus(&app.search_line.focus_handle(cx), cx));
        cx.simulate_keystrokes("escape");
        assert_eq!(state(cx).0, None);
        app.update(cx, |app, _| app.parked = None);
        cx.simulate_keystrokes("escape");
        assert_eq!(state(cx), (None, String::new(), 0, false, false));
    }
}

#[cfg(all(test, windows))]
mod drag_out_tests {
    use super::{DRAGGED_OUT, Origin, app_in_window};
    use gpui_kit::{Modifiers, MouseButton, TestAppContext, point, px, size};

    /// A file dragged past the window's edge goes on to Windows' own drag
    /// (here only noted down) and gpui's drag ends; inside the window it
    /// stays gpui's (the whole app in a window never shown).
    #[gpui_kit::test]
    fn a_drag_past_the_edge_leaves_the_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-drag-out-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for file in ["fotos/notiz.txt", "fotos/strand.jpg"] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let fotos = tree.find_path(&root.join("fotos")).unwrap();
        let (app, mut cx) = app_in_window(cx, tree);
        let cx = &mut cx;
        cx.simulate_resize(size(px(1200.), px(800.)));
        app.update_in(cx, |app, window, cx| app.open_folder(fotos, Origin::Other, window, cx));
        cx.run_until_parked();

        let name = cx.debug_bounds("name-0").expect("the first name drawn");
        cx.simulate_mouse_down(name.center(), MouseButton::Left, Modifiers::none());
        for step in 1..=3 {
            cx.simulate_mouse_move(name.center() + point(px(0.), px(8. * step as f32)), Some(MouseButton::Left), Modifiers::none());
        }
        cx.run_until_parked();
        assert!(cx.update(|_, cx| cx.has_active_drag()), "dragged inside the window");
        assert!(DRAGGED_OUT.with_borrow(|d| d.is_empty()));

        cx.simulate_mouse_move(point(px(-20.), name.center().y), Some(MouseButton::Left), Modifiers::none());
        cx.run_until_parked();
        assert!(!cx.update(|_, cx| cx.has_active_drag()), "gpui's drag ended");
        assert_eq!(DRAGGED_OUT.with_borrow(|d| d.clone()), [vec![root.join("fotos").join("notiz.txt")]]);
    }
}

#[cfg(test)]
mod paste_tests {
    use super::app_in_window;
    use gpui_kit::{ClipboardItem, Focusable as _, TestAppContext, VisualTestContext};

    fn paste(cx: &mut VisualTestContext, text: &str) {
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.to_string())));
        cx.dispatch_action(gpui_kit::component::input::Paste);
        cx.run_until_parked();
    }

    /// A list pasted into the search line opens the search terms, a term
    /// per line; words with spaces only stay one term in the line (the
    /// whole app in a window never shown, the test platform's clipboard).
    #[gpui_kit::test]
    fn a_pasted_list_becomes_search_terms(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-paste-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("rechnung.txt"), "x").unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let (app, mut cx) = app_in_window(cx, tree);
        let cx = &mut cx;
        app.update_in(cx, |app, window, cx| window.focus(&app.search_line.focus_handle(cx), cx));

        paste(cx, "zwei worte");
        app.read_with(cx, |app, cx| {
            assert!(!app.search_expanded);
            assert_eq!(app.search_line.read(cx).value(), "zwei worte");
        });

        app.update_in(cx, |app, window, cx| app.search_line.update(cx, |i, cx| i.set_value("", window, cx)));
        paste(cx, "rechnung\r\nangebot mahnung\r\n");
        app.read_with(cx, |app, cx| {
            assert!(app.search_expanded, "the terms opened");
            assert_eq!(app.search_terms.read(cx).values(cx), ["rechnung", "angebot", "mahnung"]);
            assert_eq!(app.search_line.read(cx).value(), "");
        });
    }
}

#[cfg(test)]
mod watch_tests {
    use super::{Origin, app_in_window};
    use gpui_kit::{TestAppContext, VisualTestContext};
    use std::time::{Duration, Instant};

    fn tick(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(super::TICK);
        cx.run_until_parked();
    }

    /// A folder made outside the app shows up in the list by itself, with
    /// what is in it – also while what lies below its folder is still being
    /// scanned – and the selection stays (the whole app in a window never
    /// shown, on a folder of its own under %TEMP%, the real watcher).
    #[gpui_kit::test]
    fn a_new_folder_shows_up_by_itself(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The watcher and the scan run on threads of their own.
        cx.executor().allow_parking();
        let root = std::env::temp_dir().join(format!("platzwart-watch-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("big")).unwrap();
        std::fs::write(root.join("b.txt"), "x").unwrap();
        let mut tree = platzwart_core::scan(&root).unwrap();
        let (top, b) = (tree.find_path(&root).unwrap(), tree.find_path(&root.join("b.txt")).unwrap());
        // "big" is still being scanned: the folder above it is not complete.
        let big = tree.find_path(&root.join("big")).unwrap();
        tree.reset_dir(big).unwrap();
        let (app, mut cx) = app_in_window(cx, tree);
        let cx = &mut cx;
        app.update_in(cx, |app, window, cx| {
            app.open_folder(top, Origin::Other, window, cx);
            app.views[app.active].table.update(cx, |t, _| t.delegate_mut().select_only(b));
        });
        // Watched from the next tick on.
        tick(cx);

        std::fs::create_dir_all(root.join("neu/drin")).unwrap();
        std::fs::write(root.join("neu/drin/c.txt"), "abc").unwrap();
        let shown = |cx: &mut VisualTestContext, selected: bool| {
            app.read_with(cx, |app, cx| {
                let tree = app.tree.clone().unwrap();
                let tree = tree.borrow();
                let list = app.views[app.active].table.read(cx).delegate();
                let nodes = if selected { list.selection() } else { list.entries().to_vec() };
                nodes.into_iter().map(|n| tree.name(n).to_string()).collect::<Vec<_>>()
            })
        };
        let until = Instant::now() + Duration::from_secs(10);
        while !shown(cx, false).contains(&"neu".to_string()) {
            assert!(Instant::now() < until, "the new folder shows up: {:?}", shown(cx, false));
            std::thread::sleep(Duration::from_millis(50));
            tick(cx);
        }
        let inside = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(&root.join("neu/drin/c.txt")).is_some())
        };
        while !inside(cx) {
            assert!(Instant::now() < until, "what is in it is read");
            std::thread::sleep(Duration::from_millis(20));
            tick(cx);
        }
        assert_eq!(shown(cx, true), ["b.txt"], "the selection stays");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, windows))]
mod own_console_tests {
    use super::{PanelKind, app_in_window};
    use crate::console_panel::command_prompt;
    use gpui_kit::TestAppContext;
    use gpui_kit::component::dock::{DockPlacement, PanelId};

    /// A console tab made a panel of its own joins the dock as a tab beside
    /// the console; its last tab closed, the panel goes (the whole app in a
    /// window never shown, a Command Prompt in a pseudo console).
    #[gpui_kit::test]
    fn a_console_tab_joins_the_dock_beside_the_console(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The shell answers from threads of its own.
        cx.executor().allow_parking();
        let dir = std::env::temp_dir().join(format!("platzwart-own-console-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        let tree = platzwart_core::scan(&dir).unwrap();
        let (app, mut cx) = app_in_window(cx, tree);
        let cx = &mut cx;
        app.update_in(cx, |app, window, cx| {
            let folder = dir.clone();
            app.console.update(cx, |c, cx| c.start(command_prompt(), folder, window, cx));
            app.set_panel_open(PanelKind::Console, true, window, cx);
        });
        cx.run_until_parked();
        app.update(cx, |app, cx| app.console.update(cx, |c, cx| c.detach(0, cx)));
        cx.run_until_parked();

        let places = [DockPlacement::Bottom, DockPlacement::Center, DockPlacement::Left, DockPlacement::Right];
        let (main, own) = app.read_with(cx, |app, cx| {
            let area = app.dock.read(cx);
            let group = |id: PanelId| places.into_iter().find_map(|p| area.layout(p).and_then(|tree| tree.find_panel_node(id)));
            assert_eq!(app.own_consoles.len(), 1, "one panel of its own");
            let own = PanelId::from(app.own_consoles[0].0.entity_id());
            (group(PanelId::from(app.console.entity_id())), group(own))
        });
        assert!(main.is_some(), "the console is in the dock");
        assert_eq!(own, main, "a tab beside the console");

        let own = app.read_with(cx, |app, _| app.own_consoles[0].0.clone());
        let own_id = PanelId::from(own.entity_id());
        own.update(cx, |c, cx| c.close(0, cx));
        cx.run_until_parked();
        app.read_with(cx, |app, cx| {
            assert!(app.own_consoles.is_empty());
            assert!(app.dock.read(cx).panel(own_id).is_none(), "gone from the dock");
        });
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod command_bar_tests {
    use super::app_in_window;
    use gpui_kit::{TestAppContext, VisualTestContext, px, size};

    /// Draws a few frames (here frames come on demand only) and tells
    /// whether the panel buttons are in the command bar.
    fn panel_buttons_shown(cx: &mut VisualTestContext, width: f32) -> bool {
        cx.simulate_resize(size(px(width), px(800.)));
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        cx.debug_bounds("panel-buttons").is_some()
    }

    /// Without room in the command bar the buttons that open panels go;
    /// with room again they come back (the whole app in a window never
    /// shown, on a folder of its own instead of the drives).
    #[gpui_kit::test]
    fn panel_buttons_go_when_the_bar_is_full(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-bar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let (_app, mut cx) = app_in_window(cx, tree);
        let cx = &mut cx;

        assert!(panel_buttons_shown(cx, 2000.), "room enough");
        assert!(!panel_buttons_shown(cx, 900.), "too narrow");
        assert!(!panel_buttons_shown(cx, 905.), "still too narrow – no flickering");
        assert!(panel_buttons_shown(cx, 2000.), "back with room");
    }
}

#[cfg(test)]
mod lens_tests {
    use super::app_in_window;
    use gpui_kit::{TestAppContext, VisualTestContext};
    use platzwart_core::search::Exclusions;

    /// What the window's exclusions leave out is still kept up to date in
    /// the index (other windows see it): a hidden file that was deleted
    /// goes from it as well.
    #[gpui_kit::test]
    fn upkeep_reaches_what_is_left_out(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-lens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.log"), vec![0u8; 100]).unwrap();
        std::fs::write(root.join("b.txt"), vec![0u8; 10]).unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let (app, mut cx) = app_in_window(cx, tree);
        let cx = &mut cx;
        app.update(cx, |app, cx| app.apply_exclusions(Exclusions { extensions: vec!["log".into()], ..Default::default() }, cx));
        let sizes = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, _| {
                let tree = app.tree.clone().expect("a tree");
                let (shown, whole) = (tree.borrow(), tree.whole());
                (shown.node(shown.root()).size, whole.node(whole.root()).size)
            })
        };
        assert_eq!(sizes(cx), (10, 110), "the window leaves the log out, the index keeps it");

        app.update_in(cx, |app, window, cx| app.deleted(vec![root.join("a.log")], Ok(()), false, 0, window, cx));
        assert_eq!(sizes(cx), (10, 10), "gone from the index too");
    }
}

#[cfg(test)]
mod window_tests {
    use super::{Origin, Platzwart, app_in_window};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{Entity, Focusable as _, TestAppContext, VisualTestContext};
    use platzwart_core::search::Exclusions;
    use std::path::PathBuf;

    /// `fotos/a.log` (100), `fotos/b.txt` (10), `c.txt` (1), read into a
    /// tree (the files are gone again).
    fn sample(name: &str) -> (platzwart_core::FsTree, PathBuf) {
        let root = std::env::temp_dir().join(format!("platzwart-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, size) in [("fotos/a.log", 100), ("fotos/b.txt", 10), ("c.txt", 1)] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0u8; size]).unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        (tree, root)
    }

    /// The Platzwart in each window open.
    fn apps(cx: &mut TestAppContext) -> Vec<Entity<Platzwart>> {
        let windows = cx.update(|cx| cx.windows());
        windows
            .into_iter()
            .filter_map(|w| {
                cx.update(|cx| w.update(cx, |_, window, cx| gpui_kit::base::Root::read(window, cx).view().clone().downcast::<Platzwart>().ok()))
                    .ok()
                    .flatten()
            })
            .collect()
    }

    /// What a window sees of everything: its size.
    fn size(app: &Entity<Platzwart>, cx: &mut TestAppContext) -> u64 {
        app.read_with(cx, |app, _| {
            let tree = app.tree.as_ref().expect("a tree").borrow();
            tree.node(tree.root()).size
        })
    }

    /// Two windows on one index: each leaves out what it wants, both see
    /// what one of them deleted, a new tree reaches both, and a window
    /// closed gives its lens back.
    #[gpui_kit::test]
    fn windows_share_the_index(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (tree, root) = sample("windows");
        let (first, mut first_cx) = app_in_window(cx, tree);
        let second = cx.update(|cx| crate::app_window::open(None, None, None, cx)).expect("a second window");
        cx.run_until_parked();
        let (lens, other_lens) = (first.read_with(cx, |a, _| a.lens), second.read_with(cx, |a, _| a.lens));
        assert_ne!(lens, other_lens, "a lens each");
        assert!(first.read_with(cx, |a, _| a.index.clone()) == second.read_with(cx, |a, _| a.index.clone()), "one index");
        assert_eq!((size(&first, cx), size(&second, cx)), (111, 111));

        first.update(&mut first_cx, |app, cx| app.apply_exclusions(Exclusions { extensions: vec!["log".into()], ..Default::default() }, cx));
        assert_eq!((size(&first, cx), size(&second, cx)), (11, 111), "the exclusions of the first only");

        first.update_in(&mut first_cx, |app, window, cx| app.deleted(vec![root.join("c.txt")], Ok(()), false, 0, window, cx));
        assert_eq!((size(&first, cx), size(&second, cx)), (10, 110), "deleted in one, gone in both");

        // All drives read anew (here: another tree): both windows take it,
        // the first with its exclusions.
        let (again, _) = sample("windows-again");
        let index = first.read_with(cx, |a, _| a.index.clone());
        index.update(cx, |index, cx| index.replace(again, cx));
        cx.run_until_parked();
        assert_eq!((size(&first, cx), size(&second, cx)), (11, 111), "the new tree in both");

        // The first window closes: its lens goes (seen through it, nothing
        // is left out any more).
        drop(first);
        first_cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        assert_eq!(apps(cx).len(), 1);
        let whole = index.read_with(cx, |index, _| {
            let tree = index.tree(lens);
            let tree = tree.borrow();
            tree.node(tree.root()).size
        });
        assert_eq!(whole, 111, "the lens of the closed window is gone");
    }

    /// LocalSend is one for all windows: an offer is asked about and a note
    /// shown in the window in front only, what a send brings in the window
    /// that sent; the window in front gone, another takes over.
    #[gpui_kit::test]
    fn localsend_is_shared(cx: &mut TestAppContext) {
        use crate::nearby::NearbyEvent;
        cx.update(gpui_kit::init);
        let (tree, _) = sample("localsend");
        let (first, mut first_cx) = app_in_window(cx, tree);
        let second = cx.update(|cx| crate::app_window::open(None, None, None, cx)).expect("a second window");
        cx.run_until_parked();
        let nearby = first.read_with(cx, |a, _| a.nearby.clone());
        assert!(nearby == second.read_with(cx, |a, _| a.nearby.clone()), "one LocalSend");
        let first_window = first_cx.update(|window, _| window.window_handle());
        let second_window = cx.update(|cx| cx.windows()).into_iter().find(|w| *w != first_window).expect("its window");
        let mut second_cx = VisualTestContext::from_window(second_window, cx);
        let messages = |cx: &mut TestAppContext| {
            let message = |app: &Entity<Platzwart>, cx: &mut TestAppContext| app.read_with(cx, |a, _| a.message.as_ref().map(|m| m.to_string()));
            (message(&first, cx), message(&second, cx))
        };
        let dialogs = |first_cx: &mut VisualTestContext, second_cx: &mut VisualTestContext| {
            let open = |cx: &mut VisualTestContext| {
                cx.executor().advance_clock(std::time::Duration::from_secs(1));
                cx.run_until_parked();
                cx.update(|window, cx| window.has_active_dialog(cx))
            };
            (open(first_cx), open(second_cx))
        };

        // The second came to the front last.
        cx.update(|cx| crate::app_window::activated(second_window, cx));
        nearby.update(cx, |_, cx| cx.emit(NearbyEvent::Message { text: "received".into(), to: None }));
        cx.run_until_parked();
        assert_eq!(messages(cx), (None, Some("received".into())), "in front only");
        let from: platzwart_localsend::DeviceInfo =
            serde_json::from_value(serde_json::json!({ "alias": "Handy", "fingerprint": "f" })).expect("a device");
        nearby.update(cx, |_, cx| cx.emit(NearbyEvent::Offer(platzwart_localsend::Offer { id: 1, from, files: vec![("a.jpg".into(), 5)] })));
        assert_eq!(dialogs(&mut first_cx, &mut second_cx), (false, true), "asked once, in front");

        // What a send brings: in the window that sent.
        nearby.update(cx, |_, cx| cx.emit(NearbyEvent::Message { text: "sent".into(), to: Some(first_window) }));
        cx.run_until_parked();
        assert_eq!(messages(cx), (Some("sent".into()), Some("received".into())));

        // The window in front closes: the other one takes over.
        drop(second);
        second_cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        nearby.update(cx, |_, cx| cx.emit(NearbyEvent::Message { text: "again".into(), to: None }));
        cx.run_until_parked();
        assert_eq!(first.read_with(cx, |a, _| a.message.as_ref().map(|m| m.to_string())), Some("again".into()));
    }

    /// Ctrl+N opens another window, like Explorer on the folder shown.
    #[gpui_kit::test]
    fn ctrl_n_opens_another_window_on_the_folder(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (tree, root) = sample("ctrl-n");
        let fotos = tree.find_path(&root.join("fotos")).unwrap();
        let (app, mut window_cx) = app_in_window(cx, tree);
        app.update_in(&mut window_cx, |app, window, cx| {
            app.open_folder(fotos, Origin::Other, window, cx);
            window.focus(&app.views[app.active].panel.focus_handle(cx), cx);
        });
        window_cx.run_until_parked();
        let first_window = window_cx.update(|window, _| window.window_handle());
        window_cx.simulate_keystrokes("ctrl-n");
        cx.run_until_parked();
        let apps = apps(cx);
        assert_eq!(apps.len(), 2, "a second window");
        let new = apps.into_iter().find(|a| a != &app).expect("the new one");
        // It opens the folder once its tick found it, on the next frame.
        let new_window = cx.update(|cx| cx.windows()).into_iter().find(|w| *w != first_window).expect("its window");
        let mut new_cx = VisualTestContext::from_window(new_window, cx);
        new_cx.executor().advance_clock(super::TICK * 2);
        new_cx.update(|window, _| window.refresh());
        new_cx.run_until_parked();
        assert_eq!(new.read_with(cx, |a, _| a.current), fotos, "on the folder shown");
    }
}
