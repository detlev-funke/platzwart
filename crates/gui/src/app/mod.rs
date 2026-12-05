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
//! [`commands`], [`rename_undo`], [`searching`], [`archive`],
//! [`new_entries`], [`address_bar`], [`settings`], [`docks`], [`layout`],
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

mod address_bar;
mod archive;
mod commands;
mod docks;
mod file_views;
mod layout;
mod navigation;
mod new_entries;
mod panel_kinds;
mod render;
mod rename_undo;
mod scanning;
mod searching;
mod settings;
#[cfg(test)]
mod tests;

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

