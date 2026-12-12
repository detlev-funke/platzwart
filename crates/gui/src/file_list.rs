//! The file table: contents of the selected folder (optionally restricted to
//! search hits), or all hits flat. Explorer columns plus size share; sizes
//! grow while the scan runs. Explorer-style multi-selection, and optional
//! grouping by recency like Windows' Downloads folder.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::search::Matched;
use platzwart_core::{NodeId, NodeKind, TreeView, format};

use crate::explorer_menu;
use crate::photos;
use crate::entry_menu;
use crate::icons::{self, IconCache, SharedIcons};
use crate::folder_views;
use crate::column_fit::{self, widest};
use crate::value_filter::{self, Chosen};
use crate::model::{
    self, Command, CommandHandler, DateGroup, DragEntries, DragPreview, DropHandler, DropTarget, NewNamedHandler, RenameHandler,
    SharedTree,
};
use crate::remote_panel::DragRemote;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Col {
    Name,
    Folder,
    Size,
    /// What it takes on the drive ("size on disk").
    OnDisk,
    Share,
    Type,
    Modified,
    Created,
    Files,
    /// What photos tell (EXIF): when taken, the camera, the size in pixels.
    Taken,
    Camera,
    Dimensions,
}

/// In this order; "Date created" is hidden at first (see `HIDDEN_AT_FIRST`).
const FOLDER_COLUMNS: &[Col] = &[
    Col::Name,
    Col::Modified,
    Col::Type,
    Col::Size,
    Col::OnDisk,
    Col::Share,
    Col::Files,
    Col::Created,
    Col::Taken,
    Col::Camera,
    Col::Dimensions,
];
const FLAT_COLUMNS: &[Col] = &[
    Col::Name,
    Col::Folder,
    Col::Modified,
    Col::Type,
    Col::Size,
    Col::OnDisk,
    Col::Files,
    Col::Created,
    Col::Taken,
    Col::Camera,
    Col::Dimensions,
];
/// Columns that can be switched on, but are off until then.
const HIDDEN_AT_FIRST: &[Col] = &[Col::Created, Col::Taken, Col::Camera, Col::Dimensions];

mod build;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListMode {
    Folder(NodeId),
    /// One list, without folders.
    Flat(Flat),
}

/// What a flat list holds – worked out as the list is built (on a thread,
/// if it is long).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Flat {
    /// Every file below this folder (below the virtual root: on every drive).
    Below(NodeId),
    /// These (a search's matches) – those below the folder.
    Given(Arc<Vec<NodeId>>, NodeId),
}

impl ListMode {
    /// `entries` as one list.
    #[cfg(test)]
    pub fn flat(entries: Vec<NodeId>) -> Self {
        ListMode::Flat(Flat::Given(Arc::new(entries), 0))
    }

    /// The same place shown – a folder, every file below one, matches
    /// below one –, if maybe from other matches.
    pub fn same_place(&self, other: &ListMode) -> bool {
        match (self, other) {
            (ListMode::Folder(a), ListMode::Folder(b)) => a == b,
            (ListMode::Flat(Flat::Below(a)), ListMode::Flat(Flat::Below(b))) => a == b,
            (ListMode::Flat(Flat::Given(_, a)), ListMode::Flat(Flat::Given(_, b))) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SortOrder {
    col: Col,
    descending: bool,
}

/// Where an entry is: among the entries, and its row (none in a folded
/// group).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    entry: usize,
    row: Option<usize>,
}

/// How a folder without a sort order of its own is sorted.
const DEFAULT_SORT: SortOrder = SortOrder { col: Col::Name, descending: false };

/// From how many rows a column's texts are measured on a thread (see
/// `fit_column`).
const FIT_THREAD_FROM: usize = 2_000;

/// Marking a range by dragging from outside the names.
struct Marquee {
    /// The row it started on; `None`: the empty area below the last row.
    anchor: Option<NodeId>,
    /// What was selected before (kept with Ctrl).
    base: HashSet<NodeId>,
    last: Option<NodeId>,
}

/// The changes of the selection and of the list: what is worked out from
/// both is kept for these.
type SelectionKey = (u64, u64);

/// What the status bar tells of a list (see [`FileList::totals`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Totals {
    /// The size of all entries.
    pub size: u64,
    pub selected: usize,
    pub selected_size: u64,
}

/// The entries selected; counts its changes (every change goes through
/// `DerefMut`).
#[derive(Default)]
struct Selected {
    set: HashSet<NodeId>,
    changes: u64,
}

impl std::ops::Deref for Selected {
    type Target = HashSet<NodeId>;

    fn deref(&self) -> &HashSet<NodeId> {
        &self.set
    }
}

impl std::ops::DerefMut for Selected {
    fn deref_mut(&mut self) -> &mut HashSet<NodeId> {
        self.changes += 1;
        &mut self.set
    }
}

/// A line of the table: a group heading or an entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Group { group: DateGroup, count: usize, size: u64 },
    Entry(NodeId),
}

pub struct FileList {
    /// How often it was built (tests count it).
    #[cfg(test)]
    pub rebuilds: usize,
    tree: Option<SharedTree>,
    mode: ListMode,
    /// While searching: only hits and folders containing hits.
    filter: Option<Arc<HashSet<NodeId>>>,
    /// While searching: what of the matches lies below each folder – the
    /// "Files", "Size" and "Share" columns count only that then.
    matched: Option<Arc<HashMap<NodeId, Matched>>>,
    /// All entries in display order (also those in collapsed groups).
    entries: Vec<NodeId>,
    rows: Vec<Row>,
    sort: SortOrder,
    grouped: bool,
    /// Large tiles instead of the table (set per folder, see `folder_views`).
    tiles: bool,
    /// The folder whose own view settings are in effect.
    view_of: Option<PathBuf>,
    /// How wide texts are drawn here (fitting a column to its content).
    measure: column_fit::Measure,
    /// From how many rows a column is measured on a thread: shaping each
    /// text holds the window a while (100,000 rows: seconds).
    fit_thread_from: usize,
    /// Measuring a column on a thread; what it found, for `fit_column`.
    fitting: Option<Task<()>>,
    fitted: Option<(Col, Pixels)>,
    /// How often a thread measured (tests).
    #[cfg(test)]
    fits_on_thread: usize,
    hidden_cols: HashSet<Col>,
    /// The order of the columns in a folder and in a flat list; moving a
    /// column title changes it.
    folder_order: Vec<Col>,
    flat_order: Vec<Col>,
    widths: HashMap<Col, Pixels>,
    /// Per column, the values to show (chosen in its value filter).
    value_filters: HashMap<Col, HashSet<String>>,
    /// The value filter open (a right-click on a column's title).
    value_popup: Option<value_filter::Popup<Col>>,
    /// How often a value filter counted on a thread (tests).
    #[cfg(test)]
    thread_counts: u64,
    /// Sorted by what photos tell: the photos' generation then (more
    /// arrived since: sorted anew).
    photo_generation: u64,
    /// The folder's entries before the value filters, for the counts in
    /// the value filter.
    unfiltered: Vec<NodeId>,
    collapsed: HashSet<DateGroup>,
    selection: Selected,
    /// Counts the changes of `entries` (see [`Self::selected`]).
    listed: u64,
    /// Where each entry is (made with the list, for a long one on its
    /// thread); `None` while the list shown is kept meanwhile – then it is
    /// looked for (see [`Self::place`]).
    places: Option<HashMap<NodeId, Place>>,
    /// How often an entry was looked for in the list (tests).
    #[cfg(test)]
    looked_for: std::cell::Cell<usize>,
    /// The selection in list order, and the changes of both then.
    in_order: std::cell::RefCell<Option<(SelectionKey, Arc<[NodeId]>)>>,
    /// What [`Self::totals`] told, and the changes of the list, the
    /// selection and the tree then.
    totals: std::cell::RefCell<Option<((SelectionKey, u64), Totals)>>,
    /// How often those were worked out (tests).
    #[cfg(test)]
    totals_made: std::cell::Cell<usize>,
    /// Dragging the selection: what it drags, and the selection's changes
    /// and the tree's structure then (see [`Self::selection_drag`]).
    drag: Option<((u64, u64), DragEntries)>,
    /// How often that was made (tests).
    #[cfg(test)]
    drags_made: usize,
    anchor: Option<NodeId>,
    cursor: Option<NodeId>,
    on_command: Option<CommandHandler>,
    /// Applies a name typed in place (F2).
    on_rename: Option<RenameHandler>,
    /// Takes the name of an entry just made ("New"), or (Escape) takes it
    /// away again.
    on_new_named: Option<NewNamedHandler>,
    /// The name being edited in place: the entry and its text field.
    editing: Option<Editing>,
    on_drop: Option<DropHandler>,
    icons: Option<SharedIcons>,
    /// Set by the name cell's mouse-down, read by the row's right after.
    press_on_name: bool,
    /// The row right-clicked, for the menu around the table (see
    /// `context_menu`).
    menu_row: Option<NodeId>,
    /// Set by row and heading mouse-downs, so the panel can tell a click
    /// on the empty area below the rows.
    press_handled: bool,
    marquee: Option<Marquee>,
    /// The rubber band drawn while marking: where it started, where the
    /// pointer is (window coordinates).
    band: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Builds long lists on a thread (none: every list here).
    builder: Option<build::Builder>,
    /// A list being built on a thread.
    building: Option<build::Building>,
    /// Counts the builds on threads (to tell which came back).
    builds: u64,
    /// From how many entries on a list is built on a thread.
    thread_from: usize,
    /// What the rows shown were built from, and how long that took.
    made_from: Option<build::Recipe>,
    cost: Duration,
}

impl FileList {
    pub fn new() -> Self {
        Self {
            #[cfg(test)]
            rebuilds: 0,
            tree: None,
            mode: ListMode::Folder(0),
            filter: None,
            matched: None,
            entries: Vec::new(),
            rows: Vec::new(),
            sort: DEFAULT_SORT,
            grouped: false,
            tiles: false,
            view_of: None,
            measure: column_fit::Measure::default(),
            fit_thread_from: FIT_THREAD_FROM,
            fitting: None,
            fitted: None,
            #[cfg(test)]
            fits_on_thread: 0,
            hidden_cols: HIDDEN_AT_FIRST.iter().copied().collect(),
            folder_order: FOLDER_COLUMNS.to_vec(),
            flat_order: FLAT_COLUMNS.to_vec(),
            widths: HashMap::new(),
            value_filters: HashMap::new(),
            value_popup: None,
            #[cfg(test)]
            thread_counts: 0,
            photo_generation: 0,
            unfiltered: Vec::new(),
            collapsed: HashSet::new(),
            selection: Selected::default(),
            listed: 0,
            places: None,
            #[cfg(test)]
            looked_for: Default::default(),
            in_order: Default::default(),
            totals: Default::default(),
            #[cfg(test)]
            totals_made: Default::default(),
            drag: None,
            #[cfg(test)]
            drags_made: 0,
            anchor: None,
            cursor: None,
            on_command: None,
            on_rename: None,
            on_new_named: None,
            editing: None,
            on_drop: None,
            icons: None,
            press_on_name: false,
            menu_row: None,
            press_handled: false,
            marquee: None,
            band: None,
            builder: None,
            building: None,
            builds: 0,
            thread_from: build::THREAD_FROM,
            made_from: None,
            cost: Duration::ZERO,
        }
    }

    /// The text size its cells were last drawn in (tests).
    #[cfg(test)]
    pub fn text_size(&self, window: &Window) -> Pixels {
        self.measure.text_size(window)
    }

    pub fn set_icons(&mut self, icons: SharedIcons) {
        self.icons = Some(icons);
    }

    pub fn set_handlers(&mut self, command: CommandHandler, drop: DropHandler) {
        self.on_command = Some(command);
        self.on_drop = Some(drop);
    }

    pub fn set_rename_handler(&mut self, handler: RenameHandler) {
        self.on_rename = Some(handler);
    }

    pub fn set_new_named_handler(&mut self, handler: NewNamedHandler) {
        self.on_new_named = Some(handler);
    }

    /// The text field of `node`, while its name is edited in place.
    pub fn editing_input(&self, node: NodeId) -> Option<Entity<InputState>> {
        self.editing.as_ref().filter(|e| e.node == node).map(|e| e.input.clone())
    }

    /// Whether a name is being edited in place (keys go to the text field).
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    pub fn set_tree(&mut self, tree: SharedTree) {
        self.tree = Some(tree);
        self.mode = ListMode::Folder(0);
        self.filter = None;
        self.clear_selection();
        self.rebuild();
    }

    pub fn mode(&self) -> &ListMode {
        &self.mode
    }

    /// Switch mode. The caller must `refresh` the table, since the columns
    /// differ between folder and flat view and each folder has its own sort
    /// order (the arrow in the head).
    pub fn set_mode(&mut self, mode: ListMode) {
        // Elsewhere: nothing selected. The same place with other matches:
        // what is still there stays selected.
        if !mode.same_place(&self.mode) {
            self.clear_selection();
        }
        self.mode = mode;
        self.take_folder_view();
        self.rebuild();
    }

    /// What a folder shows of its entries while searching (`None`: all).
    /// Takes effect with the next [`Self::rebuild`].
    pub fn set_filter(&mut self, filter: Option<Arc<HashSet<NodeId>>>) {
        self.filter = filter;
    }

    /// The matches below each folder while searching (`None`: all files count).
    pub fn set_matched(&mut self, matched: Option<Arc<HashMap<NodeId, Matched>>>) {
        self.matched = matched;
    }

    /// The files below folder `id` that count: while searching the matches.
    fn files_of(&self, tree: &TreeView, id: NodeId) -> u64 {
        files_counted(tree, id, self.matched.as_deref())
    }

    /// The size that counts: of a folder while searching, its matches.
    fn size_of(&self, tree: &TreeView, id: NodeId) -> u64 {
        size_counted(tree, id, self.matched.as_deref())
    }

    /// What it takes on the drive, of what counts (see `size_of`).
    fn on_disk_of(&self, tree: &TreeView, id: NodeId) -> u64 {
        on_disk_counted(tree, id, self.matched.as_deref())
    }

    /// The share of the parent's size, of what counts.
    fn share_of(&self, tree: &TreeView, id: NodeId) -> f64 {
        share_counted(tree, id, self.matched.as_deref())
    }

    pub fn is_grouped(&self) -> bool {
        self.grouped
    }

    pub fn set_grouped(&mut self, grouped: bool) {
        self.grouped = grouped;
        if grouped && self.sort.col == Col::Name {
            // Grouping by recency reads best newest first, like Downloads.
            self.sort = SortOrder { col: Col::Modified, descending: true };
        }
        self.rebuild();
    }

    /// Large tiles instead of the table (not in "This PC").
    pub fn shows_tiles(&self) -> bool {
        self.tiles && !self.is_this_pc()
    }

    /// The folder shown, unless "This PC" or a flat list.
    fn folder_path(&self) -> Option<PathBuf> {
        let ListMode::Folder(id) = self.mode else { return None };
        let tree = self.tree.as_ref()?.borrow();
        (id != tree.root()).then(|| tree.path(id))
    }

    /// Into another folder: what was set in it, the rest as a folder starts
    /// (details, by name, ungrouped). "This PC" and flat lists keep the
    /// view as it is; back from a flat list, the folder's own returns.
    fn take_folder_view(&mut self) {
        if matches!(self.mode, ListMode::Flat(_)) {
            self.view_of = None;
        }
        let Some(path) = self.folder_path() else { return };
        if self.view_of.as_ref() == Some(&path) {
            return;
        }
        let view = folder_views::get(&path);
        self.tiles = view.tiles.unwrap_or(false);
        self.grouped = view.grouped.unwrap_or(false);
        self.sort = view
            .sort
            .and_then(|(id, descending)| self.all_columns().iter().find(|col| col.id() == id).map(|&col| SortOrder { col, descending }))
            .unwrap_or(DEFAULT_SORT);
        self.collapsed.clear();
        self.view_of = Some(path);
    }

    fn remember(&self, change: impl FnOnce(&mut folder_views::FolderView)) {
        if let Some(path) = self.folder_path() {
            folder_views::update(&path, change);
        }
    }

    /// Details or tiles, chosen here: remembered for the folder.
    pub fn choose_tiles(&mut self, tiles: bool) {
        self.tiles = tiles;
        self.remember(|view| view.tiles = Some(tiles));
    }

    /// The sort order was chosen here: remembered for the folder.
    pub fn remember_sort(&self) {
        let sort = (self.sort.col.id().to_string(), self.sort.descending);
        self.remember(|view| view.sort = Some(sort));
    }

    /// Date groups on or off, chosen here: remembered for the folder (and
    /// the sort order, where grouping changed it).
    pub fn choose_grouped(&mut self, grouped: bool) {
        let col = self.sort.col;
        self.set_grouped(grouped);
        let sort = (col != self.sort.col).then(|| (self.sort.col.id().to_string(), self.sort.descending));
        self.remember(|view| {
            view.grouped = Some(grouped);
            if sort.is_some() {
                view.sort = sort;
            }
        });
    }

    fn toggle_group(&mut self, group: DateGroup) {
        if !self.collapsed.remove(&group) {
            self.collapsed.insert(group);
        }
        self.rebuild();
    }

    /// The folder view of the virtual root shows the drive overview instead.
    pub fn is_this_pc(&self) -> bool {
        self.mode == ListMode::Folder(0) && self.filter.is_none()
    }

    pub fn row_of(&self, node: NodeId) -> Option<usize> {
        self.place(node)?.row
    }

    /// Where `node` is in the list: looked up – the arrows, Shift and the
    /// band go from entry to entry without going through a long list –,
    /// or looked for while the list kept meanwhile has no index.
    fn place(&self, node: NodeId) -> Option<Place> {
        if let Some(places) = &self.places {
            return places.get(&node).copied();
        }
        #[cfg(test)]
        self.looked_for.set(self.looked_for.get() + 1);
        let entry = self.entries.iter().position(|&e| e == node)?;
        Some(Place { entry, row: self.rows.iter().position(|&r| r == Row::Entry(node)) })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn entries(&self) -> &[NodeId] {
        &self.entries
    }

    /// The entries in the table's order (without those of folded groups).
    pub fn shown(&self) -> Vec<NodeId> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                Row::Entry(node) => Some(*node),
                Row::Group { .. } => None,
            })
            .collect()
    }

    fn entry_at(&self, row: usize) -> Option<NodeId> {
        match self.rows.get(row)? {
            Row::Entry(node) => Some(*node),
            Row::Group { .. } => None,
        }
    }

    // --- selection ------------------------------------------------------------

    /// Selected entries in display order.
    pub fn selection(&self) -> Vec<NodeId> {
        self.selected().to_vec()
    }

    /// The entries selected, in list order: worked out once for each
    /// selection and list – the window asks each frame and tick.
    pub fn selected(&self) -> Arc<[NodeId]> {
        let key = (self.selection.changes, self.listed);
        let mut known = self.in_order.borrow_mut();
        if let Some((made_for, nodes)) = &*known
            && *made_for == key
        {
            return nodes.clone();
        }
        let nodes: Arc<[NodeId]> = self.entries.iter().copied().filter(|n| self.selection.contains(n)).collect();
        *known = Some((key, nodes.clone()));
        nodes
    }

    /// How big the entries are, all and those selected: worked out once
    /// for each list, selection and state of the tree – the status bar
    /// asks each frame.
    pub fn totals(&self, tree: &TreeView) -> Totals {
        let key = ((self.selection.changes, self.listed), tree.version());
        if let Some((made_for, totals)) = *self.totals.borrow()
            && made_for == key
        {
            return totals;
        }
        let size = |nodes: &[NodeId]| nodes.iter().map(|&n| tree.node(n).size).sum::<u64>();
        let selected = self.selected();
        let totals = Totals { size: size(&self.entries), selected: selected.len(), selected_size: size(&selected) };
        *self.totals.borrow_mut() = Some((key, totals));
        #[cfg(test)]
        self.totals_made.set(self.totals_made.get() + 1);
        totals
    }

    /// How often [`Self::totals`] worked them out (tests).
    #[cfg(test)]
    pub fn totals_made(&self) -> usize {
        self.totals_made.get()
    }

    /// What dragging the selection drags: made once for each selection –
    /// every selected row drawn offers it, a whole list may be selected –,
    /// the paths only once it is dragged.
    fn selection_drag(&mut self, tree: &TreeView) -> DragEntries {
        let key = (self.selection.changes, tree.structure_version());
        if let Some((made_for, drag)) = &self.drag
            && *made_for == key
        {
            return drag.clone();
        }
        let Some(handle) = self.tree.as_ref().map(|t| t.handle()) else { return DragEntries::from_nodes(tree, self.selection()) };
        let drag = DragEntries::found_later(handle, self.selection());
        self.drag = Some((key, drag.clone()));
        #[cfg(test)]
        {
            self.drags_made += 1;
        }
        drag
    }

    pub fn cursor(&self) -> Option<NodeId> {
        self.cursor
    }

    /// Where `node` is on disk.
    pub fn path_of(&self, node: NodeId) -> Option<PathBuf> {
        self.tree.as_ref().map(|tree| tree.borrow().path(node))
    }

    /// Mouse down outside the name: clear (or with Ctrl keep) the selection
    /// and start marking a range by dragging.
    fn start_marquee(&mut self, node: NodeId, modifiers: Modifiers, position: Point<Pixels>) {
        self.band = Some((position, position));
        // Without Ctrl the range replaces the selection; with Ctrl it is
        // added to what was selected before this press.
        let additive = modifiers.control || modifiers.platform && cfg!(target_os = "macos");
        let mut base = if additive { self.selection.clone() } else { HashSet::new() };
        base.remove(&node);
        let anchor = if modifiers.shift { self.anchor.unwrap_or(node) } else { node };
        self.marquee = Some(Marquee { anchor: Some(anchor), base, last: Some(node) });
    }

    /// The pointer moved over `node`: mark everything from the start row to
    /// here. Returns whether the selection changed.
    fn extend_marquee(&mut self, node: NodeId, position: Point<Pixels>, pressed: Option<MouseButton>) -> bool {
        let Some(marquee) = &mut self.marquee else { return false };
        if pressed != Some(MouseButton::Left) {
            // The button went up outside the table.
            self.marquee = None;
            self.band = None;
            return true;
        }
        if let Some((_, current)) = &mut self.band {
            *current = position;
        }
        if marquee.last == Some(node) {
            // The band still moved.
            return true;
        }
        marquee.last = Some(node);
        let (anchor, mut selection) = (marquee.anchor, marquee.base.clone());
        // Started below the last row: from there up to the pointer.
        let a = match anchor {
            Some(anchor) => self.row_of(anchor),
            None => self.rows.len().checked_sub(1),
        };
        let (Some(a), Some(b)) = (a, self.row_of(node)) else { return false };
        selection.extend((a.min(b)..=a.max(b)).filter_map(|r| self.entry_at(r)));
        *self.selection = selection;
        self.anchor = Some(anchor.or_else(|| self.entry_at(a)).unwrap_or(node));
        self.cursor = Some(node);
        true
    }

    /// A press that no row or heading handled: on the empty area below the
    /// last entry. Clears the selection (with Ctrl it stays), like Explorer,
    /// and starts a band selection from there.
    pub fn background_pressed(&mut self, modifiers: Modifiers, position: Point<Pixels>) -> bool {
        if std::mem::take(&mut self.press_handled) {
            return false;
        }
        self.band = Some((position, position));
        let additive = modifiers.control || modifiers.platform && cfg!(target_os = "macos");
        let base = if additive { self.selection.clone() } else { HashSet::new() };
        let had = !self.selection.is_empty() && !additive;
        if !additive {
            self.clear_selection();
        }
        self.marquee = Some(Marquee { anchor: None, base, last: None });
        had
    }

    /// The button went up: the band selection ends.
    pub fn end_marquee(&mut self) {
        self.marquee = None;
        self.band = None;
    }

    /// The pointer moved (anywhere over the list) while marking: the band
    /// follows. Returns whether there is something to draw anew.
    pub fn move_band(&mut self, position: Point<Pixels>, pressed: Option<MouseButton>) -> bool {
        if self.marquee.is_none() {
            return false;
        }
        if pressed != Some(MouseButton::Left) {
            self.end_marquee();
            return true;
        }
        match &mut self.band {
            Some((_, current)) if *current != position => {
                *current = position;
                true
            }
            _ => false,
        }
    }

    /// The rubber band to draw, once it is more than a click.
    pub fn band(&self) -> Option<Bounds<Pixels>> {
        let (start, end) = self.band?;
        let bounds = Bounds::from_corners(
            point(start.x.min(end.x), start.y.min(end.y)),
            point(start.x.max(end.x), start.y.max(end.y)),
        );
        (bounds.size.width > px(3.) || bounds.size.height > px(3.)).then_some(bounds)
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.anchor = None;
        self.cursor = None;
    }

    pub fn select_only(&mut self, node: NodeId) {
        self.selection.clear();
        self.selection.insert(node);
        self.anchor = Some(node);
        self.cursor = Some(node);
    }

    /// Selects just what of `nodes` the list shows – a node it does not
    /// show by the folder above it that it shows (pasted into a folder
    /// there) – with the cursor and the anchor on the first of them. The
    /// row of that one; `None`, and nothing changes, if none is shown.
    pub fn select_shown(&mut self, nodes: &[NodeId]) -> Option<usize> {
        let tree = self.tree.clone()?;
        let tree = tree.whole();
        let mut rows: Vec<(usize, NodeId)> =
            nodes.iter().filter_map(|&n| tree.ancestors_and_self(n).find_map(|a| Some((self.row_of(a)?, a)))).collect();
        rows.sort_unstable();
        rows.dedup();
        let &(first_row, first) = rows.first()?;
        *self.selection = rows.iter().map(|&(_, node)| node).collect();
        self.anchor = Some(first);
        self.cursor = Some(first);
        Some(first_row)
    }

    pub fn select_all(&mut self) {
        self.selection.extend(self.entries.iter().copied());
    }

    fn toggle(&mut self, node: NodeId) {
        if !self.selection.remove(&node) {
            self.selection.insert(node);
        }
        self.anchor = Some(node);
        self.cursor = Some(node);
    }

    fn select_range_to(&mut self, node: NodeId, add: bool) {
        let position = |n: NodeId| Some(self.place(n)?.entry);
        let (Some(from), Some(to)) = (self.anchor.and_then(position), position(node)) else {
            return self.select_only(node);
        };
        if !add {
            self.selection.clear();
        }
        let (from, to) = (from.min(to), from.max(to));
        self.selection.extend(self.entries[from..=to].iter().copied());
        self.cursor = Some(node);
    }

    /// Mouse click on a row, with Explorer's modifier rules.
    pub fn click(&mut self, node: NodeId, modifiers: Modifiers) {
        if modifiers.shift {
            self.select_range_to(node, modifiers.control);
        } else if modifiers.control || modifiers.platform && cfg!(target_os = "macos") {
            self.toggle(node);
        } else {
            self.select_only(node);
        }
    }

    /// Arrow keys: move the cursor by `delta` visible entries (group
    /// headings are skipped) – selecting the entry, extending the selection
    /// to it (Shift) or leaving the selection as it is (Ctrl). Returns the
    /// new row.
    pub fn move_cursor(&mut self, delta: isize, how: Move) -> Option<usize> {
        let is_entry = |row: &usize| matches!(self.rows[*row], Row::Entry(_));
        let steps = delta.unsigned_abs();
        // From the cursor's row on, at most to the first or the last entry;
        // without the cursor shown, the first.
        let row = match self.cursor.and_then(|c| self.row_of(c)) {
            Some(from) if delta < 0 => (0..from).rev().filter(is_entry).take(steps).last().unwrap_or(from),
            Some(from) => (from + 1..self.rows.len()).filter(is_entry).take(steps).last().unwrap_or(from),
            None => (0..self.rows.len()).find(is_entry)?,
        };
        let node = self.entry_at(row)?;
        match how {
            Move::Select => self.select_only(node),
            Move::Extend => self.select_range_to(node, false),
            Move::Cursor => self.cursor = Some(node),
        }
        Some(row)
    }

    /// Ctrl+Space: the entry at the cursor joins the selection or leaves it
    /// (without a cursor, the first entry). Whether there was one.
    pub fn toggle_cursor(&mut self) -> bool {
        let Some(node) = self.cursor.filter(|&c| self.place(c).is_some()).or_else(|| self.entries.first().copied()) else {
            return false;
        };
        self.toggle(node);
        true
    }

    /// The entry the cursor is on while it is not selected (moved with
    /// Ctrl): drawn with a frame.
    pub fn framed(&self) -> Option<NodeId> {
        self.cursor.filter(|c| !self.selection.contains(c))
    }

    // --- display ----------------------------------------------------------------

    fn all_columns(&self) -> &[Col] {
        match self.mode {
            ListMode::Folder(_) => &self.folder_order,
            ListMode::Flat(_) => &self.flat_order,
        }
    }

    fn order_mut(&mut self) -> &mut Vec<Col> {
        match self.mode {
            ListMode::Folder(_) => &mut self.folder_order,
            ListMode::Flat(_) => &mut self.flat_order,
        }
    }

    /// The columns shown, in order.
    fn columns(&self) -> Vec<Col> {
        self.all_columns().iter().copied().filter(|c| !self.hidden_cols.contains(c)).collect()
    }

    fn col_at(&self, col_ix: usize) -> Col {
        self.columns().get(col_ix).copied().unwrap_or(Col::Name)
    }

    /// For the column chooser: every column with its id, its (translated)
    /// title and whether it is shown.
    pub fn column_choices(&self) -> Vec<(&'static str, &'static str, bool)> {
        self.all_columns().iter().map(|&c| (c.id(), c.title(), !self.hidden_cols.contains(&c))).collect()
    }

    /// Show or hide a column by id or title (the name column always stays).
    /// The caller must `refresh` the table.
    pub fn toggle_column(&mut self, column: &str) {
        let Some(&col) = self.all_columns().iter().find(|c| c.is(column) && **c != Col::Name) else {
            return;
        };
        // Shown again, or hidden now (its value filter goes with it).
        if !self.hidden_cols.remove(&col) {
            self.hidden_cols.insert(col);
            self.value_filters.remove(&col);
        }
        self.rebuild();
    }

    /// Keep widths the user dragged, so a `refresh` does not reset them.
    pub fn remember_widths(&mut self, widths: &[Pixels]) {
        for (col, width) in self.columns().into_iter().zip(widths) {
            self.widths.insert(col, *width);
        }
    }

    /// Click on a column title: sort by it, or reverse the order. The caller
    /// must `refresh` the table so the sort arrows follow.
    fn sort_by(&mut self, col: Col) {
        self.sort = if self.sort.col == col {
            SortOrder { col, descending: !self.sort.descending }
        } else {
            // Sizes, counts and dates read best largest / newest first.
            let descending = matches!(col, Col::Size | Col::OnDisk | Col::Share | Col::Modified | Col::Created | Col::Files | Col::Taken | Col::Dimensions);
            SortOrder { col, descending }
        };
        self.rebuild();
    }

    /// For the "Sort" menu: the columns shown (by their translated title),
    /// and the one sorted by – with photos in the list also when they
    /// were taken, the column shown or not.
    pub fn sort_choices(&self) -> Vec<(&'static str, bool)> {
        let mut columns = self.columns();
        if !columns.contains(&Col::Taken) && self.has_photos() {
            columns.push(Col::Taken);
        }
        columns.into_iter().map(|col| (col.title(), col == self.sort.col)).collect()
    }

    /// Whether the list holds photos (by their endings).
    fn has_photos(&self) -> bool {
        let Some(tree) = &self.tree else { return false };
        let tree = tree.borrow();
        self.entries.iter().any(|&n| !tree.node(n).is_dir() && platzwart_core::photo::is_photo(tree.name(n)))
    }

    /// Sorted or filtered by what photos tell, and more of them have been
    /// read since: time to sort and filter anew.
    pub fn photos_arrived(&self) -> bool {
        self.sorts_by_photos() && photos::generation() != self.photo_generation
    }

    /// Sorted or filtered by what photos tell (they are read meanwhile).
    pub fn sorts_by_photos(&self) -> bool {
        self.sort.col.is_photo() || self.value_filters.keys().any(|col| col.is_photo())
    }

    /// Sort by a column, given by its id (`"Name"`, `"Folder"`, `"Size"`,
    /// `"Share"`, `"Type"`, `"Date modified"`, `"Files"`) or by its title as
    /// `sort_choices` gives it.
    pub fn sort_by_title(&mut self, title: &str) {
        if let Some(col) = self.all_columns().iter().copied().find(|col| col.is(title))
            && col != self.sort.col
        {
            self.sort_by(col);
        }
    }

    pub fn is_descending(&self) -> bool {
        self.sort.descending
    }

    pub fn set_descending(&mut self, descending: bool) {
        self.sort.descending = descending;
        self.rebuild();
    }

    /// Shows only the values `chosen` of column `col` (`None`: all) – at
    /// once, as they are checked in its value filter.
    fn set_value_filter(&mut self, col: Col, chosen: Chosen) {
        match chosen {
            Some(chosen) => self.value_filters.insert(col, chosen),
            None => self.value_filters.remove(&col),
        };
        self.rebuild();
    }

    /// Whether a column's value filter is open: the keys are its own.
    pub fn value_filter_open(&self) -> bool {
        self.value_popup.is_some()
    }

    /// The value filter open, if any (tests).
    #[cfg(test)]
    fn value_popup(&self) -> Option<&value_filter::Popup<Col>> {
        self.value_popup.as_ref()
    }

    /// The values the open value filter shows (tests).
    #[cfg(test)]
    pub fn value_filter_values(&self, cx: &App) -> Vec<String> {
        let shown = self.value_popup.as_ref().map(|popup| popup.filter().read(cx).shown(cx));
        shown.unwrap_or_default().into_iter().map(|(value, _)| value).collect()
    }

    /// What [`Self::fit_column`] measures of `col`: each entry's cell, as
    /// `render_td` draws it.
    fn cells_to_fit(&self, tree: &TreeView, col: Col, shape: &column_fit::Shape, cx: &mut Context<TableState<Self>>) -> Vec<column_fit::FitCell> {
        use column_fit::{FitCell, FitText};
        let rem = |rems: f32| shape.rems(rems);
        let entries = self.rows.iter().filter_map(|row| match row {
            Row::Entry(node) => Some(*node),
            Row::Group { .. } => None,
        });
        let cells = entries.map(|node_id| {
            let node = tree.node(node_id);
            let text = self.text(tree, node_id, col);
            match col {
                Col::Name => {
                    let suffix = match node.kind {
                        NodeKind::Link => " ↗",
                        _ if node.has_errors => " ⚠",
                        _ => "",
                    };
                    // The icon, the name, the mark of a repository, the lists
                    // it is on; indented under a date group.
                    // The system's icon is 16 pixels, a symbol instead of it 0.875 rem.
                    let icon = match self.icons.as_ref().and_then(|i| IconCache::for_node(i, tree, node_id, false, cx)) {
                        Some(_) => px(16.),
                        None => rem(0.875),
                    };
                    let mut cell = FitCell::text(format!("{text}{suffix}"), false);
                    cell.fixed = icon + rem(0.375);
                    if node.repository {
                        cell.fixed += rem(0.375) + rem(0.75);
                    }
                    let lists = if node.is_dir() { Vec::new() } else { crate::marks::lists_known(&tree.path(node_id)) };
                    if !lists.is_empty() {
                        cell.fixed += rem(0.375) + rem(0.125) * (lists.len() - 1) as f32;
                        let badge = |text: String| FitText { text, size: Some(0.75), italic: false, add: rem(0.5), least: px(14.) };
                        cell.texts.extend(lists.into_iter().map(badge));
                    }
                    if self.grouped {
                        cell.fixed += px(14.);
                    }
                    cell
                }
                Col::Share => {
                    let mut cell = FitCell::text(text, false);
                    cell.fixed = px(50.) + rem(0.5);
                    cell
                }
                Col::Size | Col::OnDisk | Col::Files => FitCell::text(text, node.is_dir() && !node.is_complete()),
                Col::Modified => FitCell::text(text, node.is_dir()),
                Col::Folder | Col::Type | Col::Created | Col::Taken | Col::Camera | Col::Dimensions => FitCell::text(text, false),
            }
        });
        cells.collect()
    }

    fn text(&self, tree: &TreeView, node: NodeId, col: Col) -> String {
        let n = tree.node(node);
        match col {
            Col::Name => tree.display_name(node).to_string(),
            Col::Folder => tree.path(n.parent).display().to_string(),
            Col::Size if n.kind == NodeKind::Link => String::new(),
            Col::Size => format::bytes(self.size_of(tree, node)),
            Col::OnDisk if n.kind == NodeKind::Link => String::new(),
            Col::OnDisk => format::bytes(self.on_disk_of(tree, node)),
            Col::Share => format::percent(self.share_of(tree, node)),
            Col::Type => model::type_name(tree, node),
            Col::Modified => model::format_date(model::recency(tree, node)),
            Col::Created => model::format_date(n.created),
            Col::Files if n.is_dir() => format::count(self.files_of(tree, node)),
            Col::Files => String::new(),
            Col::Taken | Col::Camera | Col::Dimensions => {
                let Some(Some(photo)) = photos::known(&tree.path(node), n.modified) else { return String::new() };
                photo_text(&photo, col)
            }
        }
    }

    pub fn dropped(&self, target: NodeId, paths: Vec<std::path::PathBuf>, window: &mut Window, cx: &mut App) {
        if let Some(handler) = self.on_drop.clone() {
            window.defer(cx, move |window, cx| handler(DropTarget::Folder(target), paths, window, cx));
        }
    }

    pub fn run(&self, command: Command, node: NodeId, window: &mut Window, cx: &mut App) {
        if let Some(handler) = self.on_command.clone() {
            // Deferred: the handler updates the table this runs inside of.
            window.defer(cx, move |window, cx| handler(command, node, window, cx));
        }
    }

    fn render_group_row(&self, row_ix: usize, group: DateGroup, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        let theme = cx.theme();
        div()
            .id(("group", row_ix))
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, _: &MouseDownEvent, _, cx| {
                    let list = table.delegate_mut();
                    list.press_handled = true;
                    list.toggle_group(group);
                    cx.notify();
                }),
            )
    }
}

impl Col {
    /// The column's stable name, the same in every language.
    fn id(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Folder => "Folder",
            Col::Size => "Size",
            Col::OnDisk => "Size on disk",
            Col::Share => "Share",
            Col::Type => "Type",
            Col::Modified => "Date modified",
            Col::Created => "Date created",
            Col::Files => "Files",
            Col::Taken => "Date taken",
            Col::Camera => "Camera",
            Col::Dimensions => "Dimensions",
        }
    }

    /// The title shown, in the UI language.
    fn title(self) -> &'static str {
        match self {
            Col::Name => tr!("Name"),
            Col::Folder => tr!("Folder"),
            Col::Size => tr!("Size"),
            Col::OnDisk => tr!("Size on disk"),
            Col::Share => tr!("Share"),
            Col::Type => tr!("Type"),
            Col::Modified => tr!("Date modified"),
            Col::Created => tr!("Date created"),
            Col::Files => tr!("Files"),
            Col::Taken => tr!("Date taken"),
            Col::Camera => tr!("Camera"),
            Col::Dimensions => tr!("Dimensions"),
        }
    }

    /// A column of what photos tell (read in the background).
    fn is_photo(self) -> bool {
        matches!(self, Col::Taken | Col::Camera | Col::Dimensions)
    }

    /// Whether `name` is this column's id or its title.
    fn is(self, name: &str) -> bool {
        self.id() == name || self.title() == name
    }
}

/// What a photo tells, for column `col`.
fn photo_text(photo: &platzwart_core::photo::Photo, col: Col) -> String {
    match col {
        Col::Taken => photo.taken.and_then(photos::timestamp).map(model::format_date).unwrap_or_default(),
        Col::Camera => photo.camera.clone().unwrap_or_default(),
        _ => match (photo.width, photo.height) {
            (Some(w), Some(h)) => format!("{w} × {h}"),
            _ => String::new(),
        },
    }
}

/// A photo's size for the filter menu, in megapixels.
fn megapixel_bucket(photo: &platzwart_core::photo::Photo) -> String {
    let (Some(w), Some(h)) = (photo.width, photo.height) else { return "–".to_string() };
    match u64::from(w) * u64::from(h) {
        p if p < 2_000_000 => "< 2 MP",
        p if p < 8_000_000 => "2 – 8 MP",
        p if p < 16_000_000 => "8 – 16 MP",
        p if p < 30_000_000 => "16 – 30 MP",
        _ => "≥ 30 MP",
    }
    .to_string()
}


/// Moves the shown column `col_ix` to position `to_ix` (counted once it is
/// taken out) in `order`, which also holds the hidden columns.
fn move_column_in(order: &mut Vec<Col>, shown: &[Col], col_ix: usize, to_ix: usize) {
    let (Some(&moved), Some(&beside)) = (shown.get(col_ix), shown.get(to_ix)) else { return };
    if moved == beside {
        return;
    }
    order.retain(|&c| c != moved);
    let Some(at) = order.iter().position(|&c| c == beside) else { return };
    // To the right it lands after its new neighbour, to the left before it.
    order.insert(if to_ix > col_ix { at + 1 } else { at }, moved);
}

/// The files below folder `id` that count: with `matched`, the matches.
fn files_counted(tree: &TreeView, id: NodeId, matched: Option<&HashMap<NodeId, Matched>>) -> u64 {
    matched.map_or(tree.node(id).files, |m| m.get(&id).map_or(0, |m| m.files))
}

/// The size that counts: with `matched`, a folder's matches.
fn size_counted(tree: &TreeView, id: NodeId, matched: Option<&HashMap<NodeId, Matched>>) -> u64 {
    let node = tree.node(id);
    match matched {
        Some(m) if node.is_dir() => m.get(&id).map_or(0, |m| m.bytes),
        _ => node.size,
    }
}

/// What it takes on the drive, of what counts: with `matched`, a folder's matches.
fn on_disk_counted(tree: &TreeView, id: NodeId, matched: Option<&HashMap<NodeId, Matched>>) -> u64 {
    let node = tree.node(id);
    match matched {
        Some(m) if node.is_dir() => m.get(&id).map_or(0, |m| m.allocated),
        _ => node.allocated,
    }
}

/// The value a column filter compares: what the cell shows, coarsened
/// for sizes, dates and names so the values are worth choosing from. What
/// photos tell as far as read (also on a thread): unread ones are "…".
fn filter_value(tree: &TreeView, node: NodeId, col: Col, matched: Option<&HashMap<NodeId, Matched>>) -> String {
    let n = tree.node(node);
    match col {
        Col::Name => value_filter::first_letter(tree.display_name(node)),
        Col::Folder => tree.path(n.parent).display().to_string(),
        Col::Size => value_filter::size_bucket(size_counted(tree, node, matched)),
        Col::OnDisk => value_filter::size_bucket(on_disk_counted(tree, node, matched)),
        Col::Share => {
            let share = share_counted(tree, node, matched);
            match share {
                s if s >= 0.5 => "≥ 50 %",
                s if s >= 0.1 => "10 – 50 %",
                s if s >= 0.01 => "1 – 10 %",
                _ => "< 1 %",
            }
            .to_string()
        }
        Col::Type => model::type_name(tree, node),
        Col::Modified => {
            let today = chrono::Local::now().date_naive();
            DateGroup::of(model::recency(tree, node), today).label().to_string()
        }
        Col::Created => {
            let today = chrono::Local::now().date_naive();
            DateGroup::of(n.created, today).label().to_string()
        }
        Col::Files if !n.is_dir() => tr!("File").to_string(),
        Col::Files => value_filter::count_bucket(files_counted(tree, node, matched)),
        Col::Taken | Col::Camera | Col::Dimensions => {
            let path = tree.path(node);
            match photos::known(&path, n.modified) {
                None if platzwart_core::photo::is_photo(tree.name(node)) => "…".to_string(),
                None | Some(None) => "–".to_string(),
                Some(Some(photo)) => match col {
                    Col::Taken => photo.taken.and_then(photos::timestamp).map_or_else(
                        || "–".to_string(),
                        |at| DateGroup::of(at, chrono::Local::now().date_naive()).label().to_string(),
                    ),
                    Col::Camera => photo.camera.clone().unwrap_or_else(|| "–".to_string()),
                    _ => megapixel_bucket(&photo),
                },
            }
        }
    }
}

/// The share of the parent's size, of what counts: with `matched`, of
/// the matches.
fn share_counted(tree: &TreeView, id: NodeId, matched: Option<&HashMap<NodeId, Matched>>) -> f64 {
    if matched.is_none() {
        return tree.share_of_parent(id);
    }
    let whole = tree.ancestors_and_self(id).nth(1).map_or(0, |parent| size_counted(tree, parent, matched));
    if whole == 0 { 0.0 } else { size_counted(tree, id, matched) as f64 / whole as f64 }
}

/// A right-click on column `col`'s title: its value filter opens at `at`,
/// at once; the values are counted meanwhile – among what the list holds
/// before this column's own filter, with the other columns' filters –, a
/// long list on a thread. What is checked filters the list at once.
fn open_value_filter(table: &mut TableState<FileList>, col: Col, at: Point<Pixels>, window: &mut Window, cx: &mut Context<TableState<FileList>>) {
    fn slot(table: &mut TableState<FileList>) -> &mut Option<value_filter::Popup<Col>> {
        &mut table.delegate_mut().value_popup
    }
    let list = table.delegate();
    let chosen = list.value_filters.get(&col).cloned();
    let mut popup = value_filter::Popup::open(
        col,
        col.title(),
        chosen,
        at,
        slot,
        |table: &mut TableState<FileList>, col, chosen, cx| {
            table.delegate_mut().set_value_filter(col, chosen);
            cx.notify();
        },
        window,
        cx,
    );
    let list = table.delegate();
    if let Some(tree) = list.tree.as_ref().map(|t| t.handle()) {
        let entries = list.unfiltered.clone();
        let others: HashMap<Col, HashSet<String>> = list.value_filters.iter().filter(|(c, _)| **c != col).map(|(c, v)| (*c, v.clone())).collect();
        let matched = list.matched.clone();
        let on_thread = entries.len() >= list.thread_from;
        #[cfg(test)]
        if on_thread {
            table.delegate_mut().thread_counts += 1;
        }
        popup.count(
            on_thread,
            move || count_values(&tree.view(), col, &entries, &others, matched.as_deref()),
            // The photos not read yet are asked for on the window's thread.
            |counted: Counted| {
                for (path, modified) in counted.unread {
                    photos::want(&path, modified);
                }
                counted.counts
            },
            cx,
        );
    }
    table.delegate_mut().value_popup = Some(popup);
    cx.notify();
}

/// What [`count_values`] found.
struct Counted {
    /// Each value with how many have it.
    counts: Vec<(String, usize)>,
    /// The photos not read yet, with when they were modified.
    unread: Vec<(PathBuf, i64)>,
}

/// The values of column `col` among `entries` with how many have each –
/// of those the other columns' filters leave –, and the photos among them
/// not read yet (for a photo column).
fn count_values(
    tree: &TreeView,
    col: Col,
    entries: &[NodeId],
    others: &HashMap<Col, HashSet<String>>,
    matched: Option<&HashMap<NodeId, Matched>>,
) -> Counted {
    let mut unread = Vec::new();
    let values = entries
        .iter()
        .filter(|&&node| others.iter().all(|(&c, chosen)| chosen.contains(&filter_value(tree, node, c, matched))))
        .map(|&node| {
            if col.is_photo() {
                let (path, modified) = (tree.path(node), tree.node(node).modified);
                if photos::unknown(&path, modified) {
                    unread.push((path, modified));
                }
            }
            filter_value(tree, node, col, matched)
        });
    let counts = value_filter::count(values);
    Counted { counts, unread }
}

/// How an arrow key treats the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// Select only the entry moved to.
    Select,
    /// Shift: everything from the anchor to the entry moved to.
    Extend,
    /// Ctrl: only the cursor moves (framed); Ctrl+Space then toggles.
    Cursor,
}

fn sort_rows(tree: &TreeView, rows: &mut [NodeId], sort: SortOrder, matched: Option<&HashMap<NodeId, Matched>>) {
    let files = |id: NodeId| files_counted(tree, id, matched);
    let size = |id: NodeId| size_counted(tree, id, matched);
    // Folders first, like Explorer, for every column.
    let files_last = |id: &NodeId| !tree.node(*id).is_dir();
    match sort.col {
        Col::Name => rows.sort_by_cached_key(|id| (files_last(id), tree.display_name(*id).to_lowercase())),
        Col::Folder => rows.sort_by_cached_key(|id| tree.path(tree.node(*id).parent)),
        Col::Size | Col::Share => rows.sort_by_key(|id| (files_last(id), size(*id))),
        Col::OnDisk => rows.sort_by_key(|id| (files_last(id), on_disk_counted(tree, *id, matched))),
        Col::Type => rows.sort_by_cached_key(|id| (files_last(id), model::type_name(tree, *id))),
        Col::Modified => rows.sort_by_key(|id| (files_last(id), model::recency(tree, *id))),
        Col::Created => rows.sort_by_key(|id| (files_last(id), tree.node(*id).created)),
        Col::Files => rows.sort_by_key(|id| (files_last(id), files(*id))),
        // What photos tell, as far as read: the others (and files without) last.
        Col::Taken | Col::Camera | Col::Dimensions => {
            let photo = |id: NodeId| photos::known(&tree.path(id), tree.node(id).modified).flatten();
            match sort.col {
                Col::Taken => rows.sort_by_cached_key(|id| {
                    let taken = photo(*id).and_then(|p| p.taken);
                    (files_last(id), taken.is_some() == sort.descending, taken)
                }),
                Col::Camera => rows.sort_by_cached_key(|id| {
                    let camera = photo(*id).and_then(|p| p.camera.clone()).map(|c| c.to_lowercase());
                    (files_last(id), camera.is_some() == sort.descending, camera)
                }),
                _ => rows.sort_by_cached_key(|id| {
                    let pixels = photo(*id).and_then(|p| Some(u64::from(p.width?) * u64::from(p.height?)));
                    (files_last(id), pixels.is_some() == sort.descending, pixels)
                }),
            }
        }
    }
    if sort.descending {
        // Keep folders first when reversing.
        let split = rows.iter().position(|id| !tree.node(*id).is_dir()).unwrap_or(rows.len());
        rows[..split].reverse();
        rows[split..].reverse();
    }
}

impl TableDelegate for FileList {
    /// A column title was dragged from shown position `col_ix` to `to_ix`
    /// (its position once it is taken out). Hidden columns may sit in between,
    /// so it goes next to the column it lands beside.
    fn move_column(&mut self, col_ix: usize, to_ix: usize, _: &mut Window, _: &mut Context<TableState<Self>>) {
        let shown = self.columns();
        move_column_in(self.order_mut(), &shown, col_ix, to_ix);
    }

    fn columns_count(&self, _: &App) -> usize {
        self.columns().len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let col = self.col_at(col_ix);
        let (key, width) = match col {
            Col::Name => ("name", 320.),
            Col::Folder => ("folder", 320.),
            Col::Size => ("size", 95.),
            Col::OnDisk => ("on-disk", 110.),
            Col::Share => ("share", 120.),
            Col::Type => ("type", 150.),
            Col::Modified => ("modified", 135.),
            Col::Created => ("created", 135.),
            Col::Files => ("files", 85.),
            Col::Taken => ("taken", 135.),
            Col::Camera => ("camera", 150.),
            Col::Dimensions => ("dimensions", 110.),
        };
        let width = self.widths.get(&col).copied().unwrap_or(px(width));
        let mut column = Column::new(key, col.title()).width(width);
        if matches!(col, Col::Size | Col::OnDisk | Col::Files) {
            column = column.text_right();
        }
        // Only the sorted column shows an arrow (clicking any title sorts, see
        // render_th) – less noise in the head.
        if col == self.sort.col {
            if self.sort.descending { column.descending() } else { column.ascending() }
        } else {
            column
        }
    }

    /// The whole title area sorts on click; a right-click opens the
    /// column's value filter.
    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let col = self.col_at(col_ix);
        let filtered = self.value_filters.contains_key(&col);
        // Its value filter open: the title stands out.
        let open = self.value_popup.as_ref().is_some_and(|popup| popup.key == col);
        let theme = cx.theme();
        h_flex()
            .id(("th", col_ix))
            .debug_selector(move || format!("th-{col_ix}"))
            .size_full()
            .gap_1()
            .cursor_pointer()
            .when(matches!(col, Col::Size | Col::OnDisk | Col::Files), |this| this.justify_end())
            .when(open, |this| this.text_color(theme.primary))
            .child(col.title())
            .when(filtered, |this| {
                this.child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Funnel).xsmall().text_color(theme.primary))
            })
            .on_click(cx.listener(move |table, _: &ClickEvent, _, cx| {
                table.delegate_mut().sort_by(col);
                table.delegate().remember_sort();
                table.refresh(cx);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    open_value_filter(table, col, event.position, window, cx);
                }),
            )
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        let col = self.col_at(col_ix);
        self.sort = match sort {
            ColumnSort::Default => SortOrder { col: Col::Name, descending: false },
            ColumnSort::Ascending => SortOrder { col, descending: false },
            ColumnSort::Descending => SortOrder { col, descending: true },
        };
        self.rebuild();
        self.remember_sort();
        cx.notify();
    }

    /// Double-click on the border after a title: as wide as the widest of
    /// the column's cells – everything in it, not only the rows in view –
    /// and its title, each as `render_td` and `render_th` draw them. Very
    /// many rows are measured on a thread: the column fits once they are.
    fn fit_column(&mut self, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> Option<Pixels> {
        let col = self.col_at(col_ix);
        // What the thread found (below), handed to the table.
        if let Some((fitted, width)) = self.fitted.take()
            && fitted == col
        {
            return Some(width);
        }
        let tree = self.tree.clone()?;
        let shape = self.measure.shape(window);
        let cells = self.cells_to_fit(&tree.borrow(), col, &shape, cx);
        let mut title = self.measure.text(col.title(), window);
        if self.value_filters.contains_key(&col) {
            title += shape.rems(0.25) + shape.rems(0.75);
        }
        if col == self.sort.col {
            title += self.measure.sort_arrow(window);
        }
        if cells.len() < self.fit_thread_from {
            let texts = window.text_system();
            return widest(cells.iter().map(|cell| cell.width(&shape, texts)).chain([title]));
        }
        let text_system = cx.text_system().clone();
        let work = cx.background_executor().spawn(async move {
            let texts = WindowTextSystem::new(text_system);
            widest(cells.iter().map(|cell| cell.width(&shape, &texts)).chain([title]))
        });
        self.fitting = Some(cx.spawn_in(window, async move |table, cx| {
            let width = work.await;
            table
                .update_in(cx, |table, window, cx| {
                    let list = table.delegate_mut();
                    list.fitting = None;
                    #[cfg(test)]
                    {
                        list.fits_on_thread += 1;
                    }
                    // Where the column is now (moved meanwhile?).
                    let (Some(width), Some(col_ix)) = (width, list.columns().iter().position(|&c| c == col)) else { return };
                    list.fitted = Some((col, width));
                    table.fit_col(col_ix, window, cx);
                    table.delegate_mut().fitted = None;
                })
                .ok();
        }));
        None
    }

    fn render_header(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        // Clicks on the column titles (sorting) keep the selection.
        div().id("header").on_mouse_down(
            MouseButton::Left,
            cx.listener(|table, _: &MouseDownEvent, _, _| table.delegate_mut().press_handled = true),
        )
        // The value filter open, over everything.
        .children(self.value_popup.as_ref().map(|popup| popup.render()))
    }

    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        let node = match self.rows.get(row_ix) {
            Some(Row::Group { group, .. }) => return self.render_group_row(row_ix, *group, cx),
            Some(Row::Entry(node)) => *node,
            None => return div().id(("row", row_ix)),
        };
        let row = div().id(("row", row_ix)).debug_selector(move || format!("row-{row_ix}"));
        // Without separator lines the rows draw theirs invisible (the head keeps
        // its lines, which share the colour).
        let row = row.when(!crate::lines::enabled(cx), |row| row.border_color(gpui_kit::transparent_black()));
        let Some(tree) = self.tree.clone() else { return row };
        let tree = tree.borrow();
        let theme = cx.theme();
        let (selected_bg, accent) = (theme.list_active, theme.accent);
        let selected = self.selection.contains(&node);
        let framed = self.framed() == Some(node);
        let primary = theme.primary;
        let is_dir = tree.node(node).is_dir();

        // The name (see render_td) selects and drags; anywhere else in the
        // row clears the selection and dragging marks a range, like Explorer.
        row.when(selected, |this| this.bg(selected_bg))
            // The cursor moved with Ctrl, on an entry not selected.
            .when(framed, |this| this.border_1().border_color(primary))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                    // The keys (↑ ↓, Enter, Delete, …) go to the list clicked.
                    table.focus_handle(cx).focus(window, cx);
                    let list = table.delegate_mut();
                    list.press_handled = true;
                    let on_name = std::mem::take(&mut list.press_on_name);
                    if event.click_count >= 2 {
                        // Double-click anywhere in the row opens, like Explorer.
                        list.select_only(node);
                        list.run(Command::Open, node, window, cx);
                    } else if !on_name {
                        // Outside the name: select this row at once; dragging
                        // from here marks a range.
                        list.click(node, event.modifiers);
                        list.start_marquee(node, event.modifiers, event.position);
                    } else if !(list.selection.contains(&node) && event.modifiers == Modifiers::none()) {
                        // A plain click on a selected name keeps the selection, so it can be dragged.
                        list.click(node, event.modifiers);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |table, event: &MouseMoveEvent, _, cx| {
                if table.delegate_mut().extend_marquee(node, event.position, event.pressed_button) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseUpEvent, _, cx| {
                    let list = table.delegate_mut();
                    if list.marquee.take().is_some() {
                        list.band = None;
                        cx.notify();
                        return;
                    }
                    if event.modifiers == Modifiers::none() && list.selection.len() > 1 && list.selection.contains(&node) {
                        list.select_only(node);
                        cx.notify();
                    }
                }),
            )
            .when(is_dir, |this| {
                this.drag_over::<DragEntries>(move |style, _, _, _| style.bg(accent))
                    .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(accent))
                    .on_drop(cx.listener(move |table, entries: &DragEntries, window, cx| {
                        cx.stop_propagation();
                        if entries.nodes.contains(&node) {
                            return; // Not into itself.
                        }
                        let paths = entries.paths().iter().map(|(p, _)| p.clone()).collect();
                        table.delegate().dropped(node, paths, window, cx);
                    }))
                    .on_drop(cx.listener(move |table, paths: &ExternalPaths, window, cx| {
                        cx.stop_propagation();
                        table.delegate().dropped(node, paths.paths().to_vec(), window, cx);
                    }))
                    // From a remote host: downloaded into the folder.
                    .drag_over::<DragRemote>(move |style, _, _, _| style.bg(accent))
                    .on_drop(cx.listener(move |table, drag: &DragRemote, _, cx| {
                        cx.stop_propagation();
                        if let Some(folder) = table.delegate().path_of(node) {
                            drag.download_to(folder, cx);
                        }
                    }))
            })
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let col = self.col_at(col_ix);
        if col_ix == 0 {
            self.measure.remember(window);
        }
        let node_id = match self.rows.get(row_ix).copied() {
            Some(Row::Entry(node)) => node,
            Some(Row::Group { group, count, size }) => {
                if col_ix != 0 {
                    return div().into_any_element();
                }
                let theme = cx.theme();
                let arrow = if self.collapsed.contains(&group) { "▸" } else { "▾" };
                return h_flex()
                    .gap_2()
                    .whitespace_nowrap()
                    .text_color(theme.primary)
                    .child(div().w(px(10.)).child(arrow))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(group.label()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("({}, {})", format::count(count as u64), format::bytes(size))),
                    )
                    .into_any_element();
            }
            None => return div().into_any_element(),
        };
        let Some(tree) = self.tree.clone() else { return div().into_any_element() };
        let tree = tree.borrow();
        let node = tree.node(node_id);
        // What a photo tells is read when its row is drawn; the row follows.
        if col.is_photo() && !node.is_dir() {
            photos::get(&tree.path(node_id), node.modified, cx);
        }
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let incomplete = node.is_dir() && !node.is_complete();
        let text = self.text(&tree, node_id, col);

        match col {
            Col::Name => {
                let suffix = match node.kind {
                    NodeKind::Link => " ↗",
                    _ if node.has_errors => " ⚠",
                    _ => "",
                };
                let icon_color = if node.is_dir() { theme.primary } else { muted };
                // Being renamed in place: a text field instead of the name.
                if let Some(editing) = self.editing.as_ref().filter(|e| e.node == node_id) {
                    return h_flex()
                        .id(("rename", row_ix))
                        .w_full()
                        .gap_1p5()
                        // Clicks in the field stay there (no selecting, no marquee).
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(icons::icon_element(
                            self.icons.as_ref().and_then(|i| IconCache::for_node(i, &tree, node_id, false, cx)),
                            model::icon_for(&tree, node_id, false),
                            icon_color,
                        ))
                        .child(div().flex_1().min_w(px(0.)).child(Input::new(&editing.input).small()))
                        .into_any_element();
                }
                let drag =
                    if self.selection.contains(&node_id) { self.selection_drag(&tree) } else { DragEntries::from_nodes(&tree, vec![node_id]) };
                // Only icon and name are the "file": they select and drag.
                let name = h_flex()
                    .id(("name", row_ix))
                    .debug_selector(move || format!("name-{row_ix}"))
                    .max_w_full()
                    .min_w(px(0.))
                    .gap_1p5()
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|table, _: &MouseDownEvent, _, _| table.delegate_mut().press_on_name = true),
                    )
                    .on_drag(drag, |entries, grabbed, _, cx| cx.new(|_| DragPreview::at_pointer(entries.label(), grabbed)))
                    .external_drag_payload(|entries: &DragEntries, _, _| entries.payload())
                    // Dragged with the right button: a menu asks at the drop.
                    .capture_any_mouse_down(crate::right_drag::press)
                    .child(icons::icon_element(
                        self.icons.as_ref().and_then(|i| IconCache::for_node(i, &tree, node_id, false, cx)),
                        model::icon_for(&tree, node_id, false),
                        icon_color,
                    ))
                    .child(
                        div()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .when(node.kind == NodeKind::Link, |this| this.text_color(muted))
                            .when(node.compressed, |this| this.text_color(model::compressed_color(cx)))
                            .when(node.repository, |this| this.text_color(model::repository_color(cx)))
                            .child(format!("{text}{suffix}")),
                    )
                    .when(node.repository, |this| this.child(model::repository_mark(cx)));
                // The lists it is marked for ([^], [1] …).
                let marks = if node.is_dir() { None } else { crate::marks::badges(&crate::marks::lists_shown(&tree.path(node_id), cx), cx) };
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .overflow_hidden()
                    .when(self.grouped, |this| this.pl(px(14.)))
                    .child(name)
                    .children(marks)
                    .into_any_element()
            }
            Col::Share => {
                let share = self.share_of(&tree, node_id) as f32;
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .w(px(50.))
                            .h(px(8.))
                            .flex_shrink_0()
                            .rounded_sm()
                            .bg(theme.muted)
                            .child(div().h_full().rounded_sm().bg(theme.primary).w(relative(share))),
                    )
                    .child(div().text_color(muted).child(text))
                    .into_any_element()
            }
            Col::Size | Col::OnDisk | Col::Files => div()
                .w_full()
                .text_right()
                .when(incomplete, |this| this.italic().text_color(muted))
                .child(text)
                .into_any_element(),
            Col::Folder | Col::Type | Col::Modified | Col::Created | Col::Taken | Col::Camera | Col::Dimensions => div()
                .w_full()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(muted)
                .when(col == Col::Modified && node.is_dir(), |this| this.italic())
                .child(text)
                .into_any_element(),
        }
    }

    /// A row's menu is built by the menu around the table (see
    /// [`row_menu`]): there it is built in the menu's own context, which
    /// Explorer's entries need when they come later. Here it only notes the
    /// row – the table's menu stays empty, so the one around it opens.
    fn context_menu(&mut self, row_ix: usize, menu: PopupMenu, _: &mut Window, _: &mut Context<TableState<Self>>) -> PopupMenu {
        self.menu_row = self.entry_at(row_ix);
        menu
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let tree = self.tree.as_ref()?.borrow();
        match self.rows.get(row_ix)? {
            Row::Entry(node) => Some(self.text(&tree, *node, self.col_at(col_ix)).into()),
            Row::Group { group, count, .. } if col_ix == 0 => Some(format!("{} ({count})", group.label()).into()),
            Row::Group { .. } => None,
        }
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, cx: &App) -> String {
        self.cell_label(row_ix, col_ix, cx).map(|s| s.to_string()).unwrap_or_default()
    }
}

impl FileList {
    /// The row whose menu is asked for (see `context_menu`), once.
    pub fn take_menu_row(&mut self) -> Option<NodeId> {
        self.menu_row.take()
    }

    /// What the menu of `node` applies to – the selection, if `node` is
    /// part of it; else (like Explorer) `node`, selected now –, as the paths
    /// for Explorer's entries (none for drives).
    fn menu_paths(&mut self, node: NodeId, cx: &mut Context<TableState<Self>>) -> Vec<PathBuf> {
        let Some(tree) = self.tree.clone() else { return Vec::new() };
        if !self.selection.contains(&node) {
            self.select_only(node);
            cx.notify();
        }
        let tree = tree.borrow();
        if tree.node(node).parent == tree.root() {
            return Vec::new();
        }
        self.selection().into_iter().take(500).map(|n| tree.path(n)).collect()
    }

    /// The context menu of `node`, with Explorer's entries `explorer`.
    fn menu_for(&mut self, node: NodeId, menu: PopupMenu, explorer: Vec<PopupMenuItem>, window: &mut Window, cx: &mut Context<TableState<Self>>) -> PopupMenu {
        let (Some(handler), Some(tree)) = (self.on_command.clone(), self.tree.clone()) else {
            return menu;
        };
        // "New" creates in the folder shown (for search hits: next to the entry).
        let new_folder = match &self.mode {
            ListMode::Folder(folder) => *folder,
            ListMode::Flat(_) => tree.borrow().node(node).parent,
        };
        let new_item = (new_folder != tree.borrow().root()).then(|| model::new_submenu(handler.clone(), new_folder, window, cx));
        let (path, is_dir, is_drive) = {
            let tree = tree.borrow();
            (tree.path(node), tree.node(node).is_dir(), tree.node(node).parent == tree.root())
        };
        // Archives (and ZIP containers like docx) can be unpacked: those
        // among what the menu is about – the selection, if the entry is in
        // it (two are enough to tell).
        let extract_to = {
            let tree = tree.borrow();
            let about: Arc<[NodeId]> = if self.is_selected(node) { self.selected() } else { Arc::from([node]) };
            let archives: Vec<&std::path::Path> = about
                .iter()
                .filter(|&&n| !tree.node(n).is_dir())
                .map(|&n| std::path::Path::new(tree.name(n)))
                .filter(|name| platzwart_archive::ExtractKind::of(name).is_some())
                .take(2)
                .collect();
            entry_menu::extract_folder(&archives)
        };
        let decrypt = !is_dir && platzwart_archive::gpg::is_encrypted(&path) && crate::crypto::gpg().is_some();
        let target = entry_menu::Target { node, is_dir, is_drive, can_pin: is_dir, extract_to, decrypt };
        entry_menu::build(menu, target, handler, new_item, explorer)
    }

    /// The context menu of the empty area – below the rows, between the
    /// tiles: for the folder shown (see `entry_menu::background`). Empty
    /// for search hits and "This PC", so none opens.
    pub fn background_menu(&mut self, menu: PopupMenu, window: &mut Window, cx: &mut Context<TableState<Self>>) -> PopupMenu {
        let (Some(handler), Some(tree)) = (self.on_command.clone(), self.tree.clone()) else {
            return menu;
        };
        let ListMode::Folder(folder) = self.mode else { return menu };
        if folder == tree.borrow().root() {
            return menu;
        }
        let new_item = model::new_submenu(handler.clone(), folder, window, cx);
        entry_menu::background(menu, folder, handler, new_item)
    }

    pub fn is_selected(&self, node: NodeId) -> bool {
        self.selection.contains(&node)
    }
}

/// The context menu of `node` in `table`'s list – for rows and for tiles –,
/// built in the menu's own context: if Explorer's entries are not read
/// yet, the menu opens without them and is built anew when they are.
pub fn row_menu(table: Entity<TableState<FileList>>, node: NodeId, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let paths = table.update(cx, |t, cx| t.delegate_mut().menu_paths(node, cx));
    let again = table.clone();
    let explorer = explorer_menu::items(paths, window, cx, move |menu, window, cx| row_menu(again, node, menu, window, cx));
    table.update(cx, |t, cx| t.delegate_mut().menu_for(node, menu, explorer, window, cx))
}

/// A name being edited in place.
struct Editing {
    node: NodeId,
    input: Entity<InputState>,
    /// Just made ("New"): Escape takes it away again.
    fresh: bool,
    _subscription: Subscription,
}

/// Starts editing the name of `node` in place (F2; `fresh`: just made
/// with "New"): the name without its extension is selected, like in
/// Explorer. Enter or leaving the field applies it, Escape (see
/// `cancel_edit`) does not – and takes a `fresh` entry away again.
pub fn start_edit(table: &mut TableState<FileList>, node: NodeId, fresh: bool, window: &mut Window, cx: &mut Context<TableState<FileList>>) {
    let Some(tree) = table.delegate().tree.clone() else { return };
    let (name, is_dir) = {
        let tree = tree.borrow();
        (tree.name(node).to_string(), tree.node(node).is_dir())
    };
    let stem = if is_dir { name.len() } else { name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len()) };
    let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
    input.update(cx, |i, cx| i.set_selected_range(0..stem, cx));
    let subscription = cx.subscribe_in(&input, window, |table, _, event: &InputEvent, window, cx| {
        if let InputEvent::PressEnter { .. } | InputEvent::Blur = event {
            finish_edit(table, true, window, cx);
        }
    });
    window.focus(&input.focus_handle(cx), cx);
    table.delegate_mut().editing = Some(Editing { node, input, fresh, _subscription: subscription });
    cx.notify();
}

/// Escape: stops editing without renaming.
pub fn cancel_edit(table: &mut TableState<FileList>, window: &mut Window, cx: &mut Context<TableState<FileList>>) {
    finish_edit(table, false, window, cx);
}

fn finish_edit(table: &mut TableState<FileList>, apply: bool, window: &mut Window, cx: &mut Context<TableState<FileList>>) {
    let Some(editing) = table.delegate_mut().editing.take() else { return };
    let name = editing.input.read(cx).value().trim().to_string();
    let node = editing.node;
    if editing.fresh {
        if let Some(handler) = table.delegate().on_new_named.clone() {
            let name = apply.then_some(name);
            window.defer(cx, move |window, cx| handler(node, name, window, cx));
        }
    } else if apply
        && !name.is_empty()
        && let Some(handler) = table.delegate().on_rename.clone()
    {
        window.defer(cx, move |window, cx| handler(node, name, window, cx));
    }
    // Back to the list – unless the field was left for something else.
    if editing.input.focus_handle(cx).is_focused(window) {
        window.focus(&table.focus_handle(cx), cx);
    }
    cx.notify();
}

#[cfg(test)]
mod tests {
    use super::{Col, FOLDER_COLUMNS, move_column_in};

    /// The arrows, Shift and Ctrl+Space find the entries by the index made
    /// with the list, not by going through it; headings are skipped, the
    /// ends hold.
    #[test]
    fn the_cursor_finds_its_place_by_the_index() {
        use super::{FileList, ListMode, Move};
        use platzwart_core::scan::Entry;
        use platzwart_core::{FsTree, Listing, NodeKind};
        use std::path::Path;
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let now = chrono::Utc::now().timestamp();
        let file = |name: &str, modified: i64| Entry { name: name.into(), kind: NodeKind::File, size: 1, allocated: 0, compressed: false, modified, created: 0, subdir: None };
        // Two groups by date: today, and long ago.
        tree.apply(Listing { token: 0, entries: vec![file("a", now), file("b", now), file("c", 0), file("d", 0)], errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|n| tree.find_path(&Path::new(root).join(n)).unwrap());
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let mut list = FileList::new();
        list.set_tree(tree);
        list.set_mode(ListMode::Folder(folder));
        list.grouped = true;
        list.rebuild();
        assert_eq!((list.row_of(a), list.row_of(b), list.row_of(c), list.row_of(d)), (Some(1), Some(2), Some(4), Some(5)), "a heading above each group");

        list.select_only(a);
        assert_eq!(list.move_cursor(1, Move::Select), Some(2));
        assert_eq!(list.move_cursor(1, Move::Select), Some(4), "over the heading");
        assert_eq!(list.move_cursor(9, Move::Extend), Some(5), "the end holds");
        let mut selected = list.selection();
        selected.sort_unstable();
        assert_eq!(selected, [c, d]);
        assert_eq!(list.move_cursor(isize::MIN, Move::Cursor), Some(1), "to the first");
        assert!(list.toggle_cursor());
        assert_eq!(list.looked_for.get(), 0, "found by the index");
    }

    fn shown(order: &[Col]) -> Vec<Col> {
        order.iter().copied().filter(|c| !super::HIDDEN_AT_FIRST.contains(c)).collect()
    }

    #[test]
    fn a_dragged_column_lands_where_it_was_dropped() {
        // Name to the right, between Type and Size (the table asks for 2).
        let mut order = FOLDER_COLUMNS.to_vec();
        let now = shown(&order);
        move_column_in(&mut order, &now, 0, 2);
        assert_eq!(shown(&order), [Col::Modified, Col::Type, Col::Name, Col::Size, Col::OnDisk, Col::Share, Col::Files]);
        // Files to the left, to position 1.
        let now = shown(&order);
        move_column_in(&mut order, &now, 6, 1);
        assert_eq!(shown(&order), [Col::Modified, Col::Files, Col::Type, Col::Name, Col::Size, Col::OnDisk, Col::Share]);
        // To the very end, past the hidden "Date created".
        let now = shown(&order);
        move_column_in(&mut order, &now, 0, 6);
        assert_eq!(shown(&order), [Col::Files, Col::Type, Col::Name, Col::Size, Col::OnDisk, Col::Share, Col::Modified]);
        assert!(order.contains(&Col::Created), "hidden columns stay");
    }

    /// While searching, folders count only their matches: in size, files
    /// and the order by size.
    #[test]
    fn folders_count_their_matches() {
        use super::{SortOrder, files_counted, size_counted, sort_rows};
        use platzwart_core::search::Matched;
        use std::collections::HashMap;
        let root = std::env::temp_dir().join(format!("platzwart-list-matched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("gross")).unwrap();
        std::fs::create_dir_all(root.join("klein")).unwrap();
        std::fs::write(root.join("gross/film.mp4"), vec![b'x'; 9000]).unwrap();
        std::fs::write(root.join("gross/a.rs"), vec![b'x'; 10]).unwrap();
        std::fs::write(root.join("klein/b.rs"), vec![b'x'; 200]).unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let (gross, klein) = (tree.find_path(&root.join("gross")).unwrap(), tree.find_path(&root.join("klein")).unwrap());
        let a = tree.find_path(&root.join("gross/a.rs")).unwrap();
        let matched: HashMap<_, _> =
            [(gross, Matched { files: 1, bytes: 10, ..Default::default() }), (klein, Matched { files: 1, bytes: 200, ..Default::default() })].into_iter().collect();

        assert_eq!(size_counted(&tree.view(platzwart_core::ALL), gross, None), 9010);
        assert_eq!(size_counted(&tree.view(platzwart_core::ALL), gross, Some(&matched)), 10);
        assert_eq!(size_counted(&tree.view(platzwart_core::ALL), a, Some(&matched)), 10, "a file keeps its size");
        assert_eq!(files_counted(&tree.view(platzwart_core::ALL), gross, Some(&matched)), 1);
        let mut rows = vec![gross, klein];
        sort_rows(&tree.view(platzwart_core::ALL), &mut rows, SortOrder { col: Col::Size, descending: true }, Some(&matched));
        assert_eq!(rows, [klein, gross], "by the size of the matches");
        sort_rows(&tree.view(platzwart_core::ALL), &mut rows, SortOrder { col: Col::Size, descending: true }, None);
        assert_eq!(rows, [gross, klein]);
    }

    /// "Size on disk": what files take on the drive, added up in folders –
    /// while searching of the matches –, and an order of its own: many
    /// small files take more than their size.
    #[test]
    fn size_on_disk_adds_up_and_sorts() {
        use super::{SortOrder, on_disk_counted, size_counted, sort_rows};
        use platzwart_core::scan::Entry;
        use platzwart_core::search::Matched;
        use platzwart_core::{FsTree, Listing, NodeKind};
        use std::collections::HashMap;
        use std::path::Path;
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let entry = |name: &str, size: u64, allocated: u64, subdir: Option<u32>| Entry {
            name: name.into(),
            kind: if subdir.is_some() { NodeKind::Dir } else { NodeKind::File },
            size,
            allocated,
            compressed: false,
            modified: 0,
            created: 0,
            subdir,
        };
        let listing = |token: u32, entries: Vec<Entry>| Listing { token, entries, errors: 0, relist: false };
        tree.apply(listing(0, vec![entry("klein", 0, 0, Some(1)), entry("gross", 0, 0, Some(2))]));
        tree.apply(listing(1, (0..10).map(|i| entry(&format!("{i}.txt"), 10, 4096, None)).collect()));
        tree.apply(listing(2, vec![entry("film.mp4", 20_000, 20_480, None)]));
        let view = tree.view(platzwart_core::ALL);
        let at = |path: &str| view.find_path(&Path::new(root).join(path)).unwrap();
        let (klein, gross) = (at("klein"), at("gross"));
        assert_eq!((size_counted(&view, klein, None), on_disk_counted(&view, klein, None)), (100, 40_960));
        assert_eq!(on_disk_counted(&view, at("gross/film.mp4"), None), 20_480);
        let mut rows = vec![klein, gross];
        sort_rows(&view, &mut rows, SortOrder { col: Col::Size, descending: true }, None);
        assert_eq!(rows, [gross, klein]);
        sort_rows(&view, &mut rows, SortOrder { col: Col::OnDisk, descending: true }, None);
        assert_eq!(rows, [klein, gross], "the small files take more on the drive");
        let matched: HashMap<_, _> = [(klein, Matched { files: 1, bytes: 10, allocated: 4096 })].into_iter().collect();
        assert_eq!(on_disk_counted(&view, klein, Some(&matched)), 4096);
        assert_eq!(on_disk_counted(&view, gross, Some(&matched)), 0);
    }

    /// Each folder keeps its own view: tiles, sort order and date groups
    /// chosen in one come back there and nowhere else. A flat list starts
    /// from the folder's view, and leaving it brings the folder's own back.
    #[test]
    fn each_folder_keeps_its_view() {
        use super::{FileList, ListMode};
        use crate::folder_views::{self, FolderView};
        let root = std::env::temp_dir().join(format!("platzwart-folder-views-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Fotos")).unwrap();
        std::fs::create_dir_all(root.join("Code")).unwrap();
        std::fs::write(root.join("Fotos/a.jpg"), b"x").unwrap();
        std::fs::write(root.join("Code/b.rs"), b"x").unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let (fotos, code) = (tree.find_path(&root.join("Fotos")).unwrap(), tree.find_path(&root.join("Code")).unwrap());
        let a = tree.find_path(&root.join("Fotos/a.jpg")).unwrap();
        let mut list = FileList::new();
        list.set_tree(crate::model::SharedTree::new(tree, platzwart_core::ALL));
        let view = |list: &FileList| (list.shows_tiles(), list.is_grouped(), list.sort.col, list.is_descending());

        list.set_mode(ListMode::Folder(fotos));
        assert_eq!(view(&list), (false, false, Col::Name, false), "as a folder starts");
        list.choose_tiles(true);
        list.sort_by_title("Size");
        list.set_descending(false);
        list.remember_sort();
        list.choose_grouped(true);
        assert_eq!(view(&list), (true, true, Col::Size, false), "grouping keeps a sort order chosen");

        list.set_mode(ListMode::Folder(code));
        assert_eq!(view(&list), (false, false, Col::Name, false), "another folder starts afresh");
        list.set_mode(ListMode::Folder(fotos));
        assert_eq!(view(&list), (true, true, Col::Size, false), "back: as chosen there");

        list.set_mode(ListMode::flat(vec![a]));
        assert_eq!(view(&list), (true, true, Col::Size, false), "a flat list starts from the folder's view");
        list.sort_by_title("Name");
        list.remember_sort();
        list.choose_tiles(false);
        list.set_mode(ListMode::Folder(fotos));
        assert_eq!(view(&list), (true, true, Col::Size, false), "what was chosen in the flat list stays there");

        // Grouping a folder sorted by name sorts it newest first: both kept.
        list.set_mode(ListMode::Folder(code));
        list.choose_grouped(true);
        list.set_mode(ListMode::Folder(fotos));
        list.set_mode(ListMode::Folder(code));
        assert_eq!(view(&list), (false, true, Col::Modified, true));
        assert_eq!(
            folder_views::get(&root.join("Code")),
            FolderView { tiles: None, sort: Some(("Date modified".into(), true)), grouped: Some(true) }
        );
        assert_eq!(folder_views::get(&root.join("Fotos")).tiles, Some(true));
    }
}

#[cfg(test)]
mod menu_tests {
    use super::{Col, FileList, ListMode, open_value_filter};
    use crate::value_filter::{self, ValueFilter};
    use gpui_kit::component::table::{DataTable, TableState};
    use gpui_kit::{
        AppContext as _, Context, Entity, Focusable as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Render, Styled as _,
        TestAppContext, VisualTestContext, Window, div, point, px, size,
    };
    use platzwart_core::scan::Entry;
    use platzwart_core::{FsTree, Listing, NodeKind};
    use std::path::Path;

    struct Host(Entity<TableState<FileList>>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(DataTable::new(&self.0))
        }
    }

    /// A folder of four files (`anker.txt` is larger), shown in a list in
    /// a window never shown.
    fn list_window(cx: &mut TestAppContext) -> (Entity<TableState<FileList>>, crate::model::SharedTree, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |(name, size): (&str, u64)| Entry { name: name.to_string(), kind: NodeKind::File, size, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        let files = [("apfel.txt", 10), ("anker.txt", 5000), ("birne.txt", 10), ("citrone.txt", 10)];
        tree.apply(Listing { token: 0, entries: files.into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            Host(table)
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let table = host.read_with(cx, |h, _| h.0.clone());
        (table, tree, cx)
    }

    fn names(table: &Entity<TableState<FileList>>, tree: &crate::model::SharedTree, cx: &mut VisualTestContext) -> Vec<String> {
        table.read_with(cx, |t, _| {
            let tree = tree.borrow();
            t.delegate().entries().iter().map(|&n| tree.name(n).to_string()).collect()
        })
    }

    fn popup_filter(table: &Entity<TableState<FileList>>, cx: &mut VisualTestContext) -> Option<Entity<ValueFilter>> {
        table.read_with(cx, |t, _| t.delegate().value_popup().map(|p| p.filter().clone()))
    }

    fn right_click(cx: &mut VisualTestContext, head: &'static str) {
        let head = cx.debug_bounds(head).expect("the column's head");
        cx.simulate_mouse_down(head.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(head.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    }

    fn click(cx: &mut VisualTestContext, selector: &str) {
        let bounds = cx.debug_bounds(selector.to_string().leak()).unwrap_or_else(|| panic!("{selector} drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    /// A right-click on a column's head opens its value filter, a table of
    /// the values with their counts. Each value checked filters the list at
    /// once – several at once –, unchecked it is back; the other columns'
    /// filters narrow what is counted. Closed, the filter stays and is
    /// checked when opened again; "Show all" lifts it.
    #[gpui_kit::test]
    fn the_value_filter_filters_live(cx: &mut TestAppContext) {
        let (table, tree, cx) = list_window(cx);
        right_click(cx, "th-0");
        let filter = popup_filter(&table, cx).expect("open");
        assert!(cx.debug_bounds("value-filter").is_some(), "drawn");
        let shown = filter.read_with(cx, |f, cx| f.shown(cx));
        assert_eq!(shown, [("A".to_string(), 2), ("B".to_string(), 1), ("C".to_string(), 1)], "counted at once (a short list)");

        click(cx, "value-filter-row-1");
        assert_eq!(names(&table, &tree, cx), ["birne.txt"], "live");
        click(cx, "value-filter-row-2");
        assert_eq!(names(&table, &tree, cx), ["birne.txt", "citrone.txt"], "two values");
        click(cx, "value-filter-row-1");
        assert_eq!(names(&table, &tree, cx), ["citrone.txt"], "unchecked: gone again");
        assert!(table.read_with(cx, |t, _| t.delegate().value_filters.contains_key(&Col::Name)));

        cx.simulate_keystrokes("escape");
        assert!(popup_filter(&table, cx).is_none(), "closed");
        let focused = cx.update(|window, cx| table.read(cx).focus_handle(cx).is_focused(window));
        assert!(focused, "the keys back with the list");
        assert_eq!(names(&table, &tree, cx), ["citrone.txt"], "the filter stays");

        // The size column counts only what the name filter leaves.
        let size_head = (0..6).find(|&ix| table.read_with(cx, |t, _| t.delegate().col_at(ix)) == Col::Size).unwrap();
        right_click(cx, format!("th-{size_head}").leak());
        let filter = popup_filter(&table, cx).expect("open");
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [(value_filter::size_bucket(10), 1)]);
        cx.simulate_keystrokes("escape");

        right_click(cx, "th-0");
        let filter = popup_filter(&table, cx).expect("open again");
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), ["C"], "checked as left");
        click(cx, "value-filter-show-all");
        assert_eq!(names(&table, &tree, cx), ["anker.txt", "apfel.txt", "birne.txt", "citrone.txt"]);
        assert!(table.read_with(cx, |t, _| t.delegate().value_filters.is_empty()));
    }

    /// The value filter opens at once; a long list's values are counted on
    /// a thread meanwhile ("Loading …"), a short one's right away.
    #[gpui_kit::test]
    fn the_value_filter_opens_at_once_and_fills_later(cx: &mut TestAppContext) {
        let (table, _, cx) = list_window(cx);
        table.update(cx, |t, _| t.delegate_mut().build_on_threads_from(1));
        let open = |cx: &mut VisualTestContext| {
            table.update_in(cx, |t, window, cx| open_value_filter(t, Col::Name, point(px(40.), px(10.)), window, cx));
            popup_filter(&table, cx).expect("open at once")
        };
        let filter = open(cx);
        assert!(filter.read_with(cx, |f, cx| f.is_counting(cx)), "counting on a thread");
        assert_eq!(table.read_with(cx, |t, _| t.delegate().thread_counts), 1);
        cx.run_until_parked();
        assert!(!filter.read_with(cx, |f, cx| f.is_counting(cx)));
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)).len(), 3, "A, B, C");

        table.update(cx, |t, _| t.delegate_mut().build_on_threads_from(super::build::THREAD_FROM));
        let filter = open(cx);
        assert!(!filter.read_with(cx, |f, cx| f.is_counting(cx)), "a short list: counted right away");
        assert_eq!(table.read_with(cx, |t, _| t.delegate().thread_counts), 1);
    }

    /// A click on a column's title sorts by it (again: the other way round);
    /// the border between two titles drags the column wider, and the width
    /// stays after the list is read again (in a window never shown).
    #[gpui_kit::test]
    fn the_head_sorts_and_resizes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let file = |(name, size): (&str, u64)| Entry { name: name.to_string(), kind: NodeKind::File, size, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: [("a.txt", 30), ("b.txt", 10), ("c.txt", 20)].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            cx.subscribe(&table, |_, table, event: &gpui_kit::component::table::TableEvent, cx| {
                if let gpui_kit::component::table::TableEvent::ColumnWidthsChanged(widths) = event {
                    table.update(cx, |t, _| t.delegate_mut().remember_widths(widths));
                }
            })
            .detach();
            Host(table)
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let table = host.read_with(cx, |h, _| h.0.clone());
        let names = |cx: &mut gpui_kit::VisualTestContext| {
            table.read_with(cx, |t, _| {
                let tree = tree.borrow();
                t.delegate().entries().iter().map(|&n| tree.name(n).to_string()).collect::<Vec<_>>()
            })
        };
        assert_eq!(names(cx), ["a.txt", "b.txt", "c.txt"]);

        // Column 3 is the size, sorted largest first.
        let size_head = cx.debug_bounds("th-3").expect("the size column's head");
        cx.simulate_click(size_head.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(names(cx), ["a.txt", "c.txt", "b.txt"], "sorted by size");
        let size_head = cx.debug_bounds("th-3").unwrap();
        cx.simulate_click(size_head.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(names(cx), ["b.txt", "c.txt", "a.txt"], "the other way round");

        let name_head = cx.debug_bounds("th-0").unwrap();
        let size_head = cx.debug_bounds("th-1").unwrap();
        let border = gpui_kit::point((name_head.right() + size_head.left()) / 2., name_head.center().y);
        cx.simulate_mouse_down(border, MouseButton::Left, Modifiers::none());
        for step in 1..=10 {
            cx.simulate_mouse_move(border + gpui_kit::point(px(10. * step as f32), px(0.)), Some(MouseButton::Left), Modifiers::none());
        }
        cx.simulate_mouse_up(border + gpui_kit::point(px(100.), px(0.)), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let wider = cx.debug_bounds("th-0").unwrap().size.width;
        assert!((wider - name_head.size.width - px(100.)).abs() < px(2.), "dragged 100 px wider: {:?} → {wider:?}", name_head.size.width);
        assert_eq!(names(cx), ["b.txt", "c.txt", "a.txt"], "dragging the border does not sort");

        table.update(cx, |t, cx| {
            t.delegate_mut().rebuild();
            t.refresh(cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("th-0").unwrap().size.width, wider, "the width stays");
    }

    /// A double-click on the border after a title fits the column to the
    /// widest of its cells: wider for a long name (all of it shown), back
    /// narrower for short ones, and the same when asked again (in a window
    /// never shown).
    #[gpui_kit::test]
    fn a_double_click_on_the_border_fits_the_column(cx: &mut TestAppContext) {
        use gpui_kit::{MouseDownEvent, MouseUpEvent, point};
        use gpui_kit::component::{Sizable as _, Size, table::DataTable};
        // As in the app: rows of a given height, the text as around the table.
        struct SizedHost(Entity<TableState<FileList>>);
        impl Render for SizedHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(DataTable::new(&self.0).with_size(Size::Size(px(26.))))
            }
        }
        cx.update(gpui_kit::init);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root), "System")]);
        let long = "ein-ziemlich-langer-dateiname-der-nicht-in-die-schmale-spalte-passt.txt";
        let file = |name: &str| Entry { name: name.to_string(), kind: NodeKind::File, size: 10, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        tree.apply(Listing { token: 0, entries: ["a.txt", long].into_iter().map(file).collect(), errors: 0, relist: false });
        let folder = tree.find_path(Path::new(root)).unwrap();
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx).row_selectable(false));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            cx.subscribe(&table, |_, table, event: &gpui_kit::component::table::TableEvent, cx| {
                if let gpui_kit::component::table::TableEvent::ColumnWidthsChanged(widths) = event {
                    table.update(cx, |t, _| t.delegate_mut().remember_widths(widths));
                }
            })
            .detach();
            SizedHost(table)
        });
        cx.simulate_resize(size(px(1600.), px(500.)));
        cx.run_until_parked();
        let table = host.read_with(cx, |h, _| h.0.clone());
        let fit = |cx: &mut gpui_kit::VisualTestContext| {
            // The next title starts a cell padding (8 px) after the border.
            let next = cx.debug_bounds("th-1").unwrap();
            let border = point(next.left() - px(8.), next.center().y);
            for click_count in 1..=2 {
                let down = MouseDownEvent { position: border, button: MouseButton::Left, modifiers: Modifiers::none(), click_count, first_mouse: false };
                cx.simulate_event(down);
                cx.simulate_event(MouseUpEvent { position: border, button: MouseButton::Left, modifiers: Modifiers::none(), click_count });
            }
            cx.run_until_parked();
            cx.debug_bounds("th-0").unwrap().size.width
        };
        let before = cx.debug_bounds("th-0").unwrap().size.width;

        let wide = fit(cx);
        assert!(wide > before, "wider for the long name: {before:?} → {wide:?}");
        // The long name (second by name) is drawn whole: as wide as its
        // text needs, inside its cell.
        let border = |cx: &mut gpui_kit::VisualTestContext| cx.debug_bounds("th-1").unwrap().left() - px(8.);
        let room = border(cx) - cx.debug_bounds("name-1").unwrap().right();
        assert!((room - px(8.)).abs() <= px(1.), "inside the column, just its padding beside it: {room:?}");
        assert_eq!(fit(cx), wide, "fitted already");

        // Only the short name left: narrower again.
        table.update(cx, |t, cx| {
            let a = tree.borrow().find_path(&Path::new(root).join("a.txt")).unwrap();
            t.delegate_mut().set_mode(ListMode::flat(vec![a]));
            t.refresh(cx);
        });
        cx.run_until_parked();
        // Very many rows (here: from one on) are measured on a thread.
        table.update(cx, |t, _| t.delegate_mut().fit_thread_from = 1);
        let narrow = fit(cx);
        assert_eq!(table.read_with(cx, |t, _| t.delegate().fits_on_thread), 1, "on a thread");
        assert!(narrow < before, "narrower for short names: {narrow:?}");
        let room = border(cx) - cx.debug_bounds("name-0").unwrap().right();
        assert!((room - px(8.)).abs() <= px(1.), "the name still fits, just so: {room:?}");
    }
}

#[cfg(test)]
mod drag_tests {
    use super::{FileList, ListMode};
    use gpui_kit::component::table::{DataTable, TableState};
    use gpui_kit::{AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, Window, div, px, size};

    struct Host(Entity<TableState<FileList>>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(DataTable::new(&self.0))
        }
    }

    /// What dragging the selection drags is made once for each selection,
    /// not by every selected row each time it is drawn; their paths are
    /// found only once dragged.
    #[gpui_kit::test]
    fn the_selection_dragged_is_made_once(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-drag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let tree = platzwart_core::scan(&dir).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        let folder = tree.node(tree.root()).first_child;
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);

        cx.update(gpui_kit::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                list.select_all();
                t.refresh(cx);
            });
            Host(table)
        });
        cx.simulate_resize(size(px(900.), px(400.)));
        let table = host.read_with(cx, |h, _| h.0.clone());
        for _ in 0..3 {
            table.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        }
        let made = |cx: &mut gpui_kit::VisualTestContext| table.read_with(cx, |t, _| t.delegate().drags_made);
        assert_eq!(made(cx), 1, "four rows selected, drawn again and again");
        let drag = table.read_with(cx, |t, _| t.delegate().drag.as_ref().map(|(_, d)| d.clone())).expect("offered");
        assert_eq!(drag.nodes.len(), 4);
        assert!(!drag.paths_found(), "no paths before it is dragged");
        assert_eq!(drag.paths().len(), 4);
        assert_eq!(drag.label(), "4 items");

        let first = table.read_with(cx, |t, _| t.delegate().entries()[0]);
        table.update(cx, |t, cx| {
            t.delegate_mut().select_only(first);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(made(cx), 2, "a new selection");
        table.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(made(cx), 2, "drawn again");
        table.update(cx, |t, cx| {
            t.delegate_mut().select_all();
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(made(cx), 3, "and another");
    }

    /// What the status bar tells – the size of all entries and of those
    /// selected – and the selection in list order are worked out once for
    /// each list and selection, not each time they are asked for.
    #[test]
    fn the_totals_are_worked_out_once() {
        let dir = std::env::temp_dir().join(format!("platzwart-totals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "aa").unwrap();
        std::fs::write(dir.join("b.txt"), "bbbb").unwrap();
        let tree = platzwart_core::scan(&dir).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        let folder = tree.node(tree.root()).first_child;
        let shared = crate::model::SharedTree::new(tree, platzwart_core::ALL);
        let mut list = FileList::new();
        list.set_tree(shared.clone());
        list.set_mode(ListMode::Folder(folder));
        list.rebuild();
        let view = shared.borrow();
        let all = list.totals(&view);
        for _ in 0..3 {
            assert_eq!(list.totals(&view), all);
        }
        assert_eq!(list.totals_made(), 1, "asked again and again");
        let size = |n| view.node(n).size;
        assert_eq!((all.size, all.selected, all.selected_size), (list.entries().iter().map(|&n| size(n)).sum(), 0, 0));
        let b = list.entries().iter().copied().find(|&n| view.name(n) == "b.txt").unwrap();
        list.select_only(b);
        let one = list.totals(&view);
        assert_eq!((one.size, one.selected, one.selected_size), (all.size, 1, size(b)));
        assert_eq!(list.totals(&view), one);
        assert_eq!(list.totals_made(), 2, "once for the new selection");
        assert_eq!(*list.selected(), [b]);
        list.select_all();
        assert_eq!(list.selected().len(), 2);
    }
}

#[cfg(test)]
mod photo_tests {
    use super::{Col, FileList, ListMode};
    use gpui_kit::component::table::{DataTable, TableState};
    use gpui_kit::{AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, Window, div, px, size};

    struct Host(Entity<TableState<FileList>>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(DataTable::new(&self.0))
        }
    }

    /// With photos in the folder "Date taken" is offered for sorting; so
    /// sorted, the order follows as their dates are read – the newest
    /// first, a file without one last –, and the camera shows in its
    /// column (drawn in a window never shown).
    #[gpui_kit::test]
    fn sorted_by_when_photos_were_taken(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sample = platzwart_core::photo::sample_jpeg;
        std::fs::write(dir.join("a_alt.jpg"), sample("2019:01:01 10:00:00", "Kamera Alt")).unwrap();
        std::fs::write(dir.join("b_neu.jpg"), sample("2024:06:30 12:00:00", "Kamera Neu")).unwrap();
        std::fs::write(dir.join("c_mitte.jpg"), sample("2021:03:15 08:00:00", "Kamera Mitte")).unwrap();
        std::fs::write(dir.join("d_notiz.txt"), "keine Aufnahme").unwrap();
        let tree = platzwart_core::scan(&dir).unwrap();
        let folder = tree.node(tree.root()).first_child;
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);

        cx.update(gpui_kit::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            Host(table)
        });
        cx.simulate_resize(size(px(900.), px(400.)));
        let table = host.read_with(cx, |h, _| h.0.clone());
        let names = |cx: &mut gpui_kit::VisualTestContext| {
            table.read_with(cx, |t, _| {
                let list = t.delegate();
                let tree = tree.borrow();
                list.entries().iter().map(|&n| tree.name(n).to_string()).collect::<Vec<_>>()
            })
        };
        let offered = table.read_with(cx, |t, _| t.delegate().sort_choices().into_iter().any(|(title, _)| title == Col::Taken.title()));
        assert!(offered, "with photos, sorting by when they were taken is offered");
        table.update(cx, |t, cx| {
            t.delegate_mut().sort_by_title("Date taken");
            crate::photos::watch(cx);
            t.refresh(cx);
        });
        let want = ["b_neu.jpg", "c_mitte.jpg", "a_alt.jpg", "d_notiz.txt"];
        for _ in 0..300 {
            cx.executor().advance_clock(crate::photos::tests_poll());
            cx.run_until_parked();
            if table.read_with(cx, |t, _| t.delegate().photos_arrived()) {
                table.update(cx, |t, cx| {
                    t.delegate_mut().rebuild();
                    cx.notify();
                });
            }
            if names(cx) == want {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(names(cx), want);
        let camera = table.read_with(cx, |t, _| {
            let list = t.delegate();
            let tree = tree.borrow();
            list.text(&tree, list.entries()[0], Col::Camera)
        });
        assert_eq!(camera, "Kamera Neu");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Sorted by when photos were taken, a long list is built on a thread
    /// too (here: from two entries on) – the photos not read yet are asked
    /// for once it is built –, and sorted anew there as they come.
    #[gpui_kit::test]
    fn sorted_by_photos_on_a_thread(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-taken-thread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sample = platzwart_core::photo::sample_jpeg;
        std::fs::write(dir.join("a_alt.jpg"), sample("2019:01:01 10:00:00", "Kamera Alt")).unwrap();
        std::fs::write(dir.join("b_neu.jpg"), sample("2024:06:30 12:00:00", "Kamera Neu")).unwrap();
        std::fs::write(dir.join("c_notiz.txt"), "keine Aufnahme").unwrap();
        let tree = platzwart_core::scan(&dir).unwrap();
        let folder = tree.node(tree.root()).first_child;
        let tree = crate::model::SharedTree::new(tree, platzwart_core::ALL);

        cx.update(gpui_kit::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(FileList::new(), window, cx));
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.build_on_threads(cx);
                list.build_on_threads_from(2);
                list.set_tree(tree.clone());
                list.set_mode(ListMode::Folder(folder));
                list.rebuild();
                t.refresh(cx);
            });
            Host(table)
        });
        cx.simulate_resize(size(px(900.), px(400.)));
        cx.run_until_parked();
        let table = host.read_with(cx, |h, _| h.0.clone());
        let names = |cx: &mut gpui_kit::VisualTestContext| {
            table.read_with(cx, |t, _| {
                let list = t.delegate();
                let tree = tree.borrow();
                list.entries().iter().map(|&n| tree.name(n).to_string()).collect::<Vec<_>>()
            })
        };
        let photo = dir.join("b_neu.jpg");
        let modified = tree.borrow().node(tree.borrow().find_path(&photo).unwrap()).modified;
        let other = dir.join("a_alt.jpg");
        let other_modified = tree.borrow().node(tree.borrow().find_path(&other).unwrap()).modified;
        let builds = table.read_with(cx, |t, _| t.delegate().thread_builds());
        table.update(cx, |t, cx| {
            t.delegate_mut().sort_by_title("Date taken");
            crate::photos::watch(cx);
        });
        assert!(table.read_with(cx, |t, _| t.delegate().is_building()), "on a thread");
        assert!(crate::photos::unknown(&photo, modified), "not asked for yet");
        let want = ["b_neu.jpg", "a_alt.jpg", "c_notiz.txt"];
        for _ in 0..300 {
            // As the panel does whenever it is drawn.
            table.update(cx, |_, cx| crate::photos::watch(cx));
            cx.executor().advance_clock(crate::photos::tests_poll());
            cx.run_until_parked();
            if table.read_with(cx, |t, _| t.delegate().photos_arrived()) {
                table.update(cx, |t, cx| {
                    t.delegate_mut().rebuild();
                    cx.notify();
                });
            }
            // Until both are read and sorted in: before, the list is in the
            // order the folder was read in, reversed – which may be the one
            // wanted by chance (macOS does not list by name).
            let read = !crate::photos::unknown(&photo, modified) && !crate::photos::unknown(&other, other_modified);
            let settled = table.read_with(cx, |t, _| !t.delegate().is_building() && !t.delegate().photos_arrived());
            if read && settled && names(cx) == want {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(names(cx), want);
        assert!(table.read_with(cx, |t, _| t.delegate().thread_builds()) >= builds + 2, "sorted anew on a thread as they came");
        std::fs::remove_dir_all(&dir).ok();
    }
}
