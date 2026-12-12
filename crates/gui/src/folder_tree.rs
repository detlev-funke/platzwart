//! Explorer-style folder tree: Quick access on top, the remote hosts (SSH),
//! then "This PC" with the drives and their folders, each with its size so far.
//! Quick access entries and subst drives unfold like folders: what is opened
//! inside one is shown there, not in the folder's own place (see [`Place`]).
//!
//! Mouse: click selects, ▸ or double-click expands, right-click opens the
//! context menu, folders can be dragged onto other folders (copy/move) or
//! onto Quick access (pin). Keyboard: ↑ ↓ Home End PgUp PgDn move, →
//! expands or enters, ← collapses or goes to the parent.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::Scrollbar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::browse::DriveInfo;
use platzwart_core::search::Matched;
use platzwart_core::{DirState, NodeId, TreeView, format, settings};

use crate::entry_menu;
use crate::explorer_menu;
use crate::favorites::{self, Favorite};
use crate::icons::{self, IconCache, SharedIcons};
use crate::index::network::Search;
use crate::model::{
    self, Command, CommandHandler, DragEntries, DragPreview, DropHandler, DropTarget, SharedTree,
};
use crate::remote_panel::DragRemote;
use crate::type_ahead::{self, TypeAhead};
use crate::value_filter::{self, Chosen, Popup};
use crate::visits::{self, Visits};
use platzwart_core::activity::Recent;

const ROW_HEIGHT: f32 = 24.0;
const INDENT: f32 = 14.0;

pub enum FolderEvent {
    Selected(NodeId),
    /// A recent folder was clicked: open it, but it does not count as a
    /// visit (the list keeps its order).
    Shortcut(NodeId),
    /// A remote host was clicked: connect (by profile name).
    Host(String),
    /// Set up the remote hosts (showing this one).
    ManageHosts(Option<String>),
    /// Set up a new remote host.
    NewHost,
    /// Start LocalSend (look for devices nearby).
    StartNearby,
    /// Send files to a LocalSend device (by fingerprint); no paths: the
    /// selection of the Files panel.
    SendTo { device: String, paths: Vec<std::path::PathBuf> },
    /// A folder was unfolded: in the network it is read now, if it waits
    /// for that (see `Index::open`).
    Unfolded(NodeId),
    /// A file changed lately was clicked: show it in its folder.
    ShowFile(std::path::PathBuf),
    /// Open (`true`) or close the Changes panel.
    ChangesPanel(bool),
    /// Switch the own filter of the changes on (`true`: with the Changes
    /// panel open at it) or off.
    OwnFilter(bool),
    /// Leave out of the changes the file (`folder: false`) or the folder
    /// at `path`, from now on.
    Exclude { path: std::path::PathBuf, folder: bool },
}

impl EventEmitter<FolderEvent> for FolderTree {}
dock_panel!(FolderTree, "folders", tr!("Folders"));

/// Visited folders shown per section.
pub const VISITS_SHOWN: usize = 4;

/// The parts above "This PC".
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Section {
    Favorites,
    Recent,
    /// The files changed last: a column beside the recent folders (see
    /// `changes`).
    Changed,
    /// The remote hosts (SSH profiles).
    Remote,
    /// The computers in the local network and their shares, read only
    /// when opened (Windows).
    Network,
    /// LocalSend: devices nearby.
    Nearby,
}

impl Section {
    /// The sections that can be folded and hidden.
    pub const VISITS: [Section; 5] = [Section::Recent, Section::Changed, Section::Network, Section::Remote, Section::Nearby];

    pub fn label(self) -> &'static str {
        match self {
            Section::Favorites => tr!("Quick access"),
            Section::Recent => tr!("Recent folders"),
            Section::Changed => tr!("Recently changed"),
            Section::Remote => tr!("Remote hosts"),
            Section::Network => tr!("Network"),
            Section::Nearby => "LocalSend",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Section::Favorites => "schnellzugriff",
            Section::Recent => "zuletzt",
            Section::Changed => "geaendert",
            Section::Remote => "fern",
            Section::Network => "netzwerk",
            Section::Nearby => "localsend",
        }
    }
}

/// What the folders in the tree are sorted by (the drives keep their order).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SortBy {
    #[default]
    Name,
    Size,
    /// What the folder takes on the drive.
    OnDisk,
    Files,
    /// The newest change in the folder or anything below it.
    Modified,
    Created,
}

impl SortBy {
    pub const ALL: [SortBy; 6] = [SortBy::Name, SortBy::Size, SortBy::OnDisk, SortBy::Files, SortBy::Modified, SortBy::Created];

    /// The titles of the Files panel's columns.
    pub fn label(self) -> &'static str {
        match self {
            SortBy::Name => tr!("Name"),
            SortBy::Size => tr!("Size"),
            SortBy::OnDisk => tr!("Size on disk"),
            SortBy::Files => tr!("Files"),
            SortBy::Modified => tr!("Date modified"),
            SortBy::Created => tr!("Date created"),
        }
    }

    fn key(self) -> &'static str {
        match self {
            SortBy::Name => "name",
            SortBy::Size => "groesse",
            SortBy::OnDisk => "auf-platte",
            SortBy::Files => "dateien",
            SortBy::Modified => "geaendert",
            SortBy::Created => "erstellt",
        }
    }

    /// Names from A, the rest the largest, the most, the newest first.
    pub fn descending_at_first(self) -> bool {
        self != SortBy::Name
    }
}

/// The tree's order: by what, and which way.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Order {
    pub by: SortBy,
    pub descending: bool,
}

/// Which sections are folded or hidden, and the order; remembered.
#[derive(Clone, Default)]
struct Sections {
    folded: HashSet<Section>,
    hidden: HashSet<Section>,
    order: Order,
}

impl Sections {
    fn load() -> Self {
        Self::parse(&settings::read(SECTIONS_FILE).unwrap_or_default())
    }

    fn parse(text: &str) -> Self {
        let mut sections = Self::default();
        for line in text.lines() {
            let Some((what, list)) = line.split_once('=') else { continue };
            let set = match what.trim() {
                "eingeklappt" => &mut sections.folded,
                "ausgeblendet" => &mut sections.hidden,
                "sortierung" => {
                    sections.order.by = SortBy::ALL.into_iter().find(|by| by.key() == list.trim()).unwrap_or_default();
                    continue;
                }
                "absteigend" => {
                    sections.order.descending = list.trim() == "ja";
                    continue;
                }
                _ => continue,
            };
            set.extend(Section::VISITS.into_iter().filter(|s| list.split(',').any(|k| k.trim() == s.key())));
        }
        sections
    }

    fn save(&self) {
        let _ = settings::write(SECTIONS_FILE, &self.text());
    }

    fn text(&self) -> String {
        let keys = |set: &HashSet<Section>| Section::VISITS.into_iter().filter(|s| set.contains(s)).map(Section::key).collect::<Vec<_>>().join(",");
        let order = format!("sortierung={}\nabsteigend={}\n", self.order.by.key(), if self.order.descending { "ja" } else { "nein" });
        format!("eingeklappt={}\nausgeblendet={}\n{order}", keys(&self.folded), keys(&self.hidden))
    }
}

const SECTIONS_FILE: &str = "ordnerbaum.txt";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Heading(Section),
    /// A Quick access entry; unfolded, its folders follow (`via` it).
    Favorite(usize),
    /// A recently visited folder – beside it the file changed last of the
    /// same place in its list (see [`Row::Changed`]).
    Visit(NodeId),
    /// Below the visited folders, a file changed lately (its place in the
    /// list of those): only in the column "Recently changed". As a menu
    /// target, the file of any row in that column.
    Changed(u8),
    /// A folder (or drive, or "This PC"); `via`: below a subst drive or a
    /// Quick access entry, which show the folders of the folder they stand
    /// for, apart from its own place.
    Node { node: NodeId, depth: u16, via: Via },
    /// A remote host (index into the hosts).
    Host(usize),
    /// "Add a host …", below the hosts.
    AddHost,
    /// "Find devices nearby" (LocalSend not started yet), or the hint
    /// while none has answered.
    StartNearby,
    /// A LocalSend device (index into the devices).
    Device(usize),
    /// Below the computers of the network: look for them (or that it does,
    /// or found none).
    FindComputers,
    /// A line between groups – Quick access, the visited folders, "This PC"
    /// with the network, the remote hosts with LocalSend –, as in
    /// Explorer's navigation pane.
    Separator,
}

impl Row {
    /// Whether it can be selected: the arrow keys pass over the others –
    /// separators and headings.
    fn takes_selection(self) -> bool {
        !matches!(self, Row::Separator | Row::Heading(_) | Row::Changed(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Selection {
    /// The Quick access entry itself.
    Favorite(usize),
    Visit(NodeId),
    Node(NodeId),
    /// A folder below a subst drive or a Quick access entry, or (the folder
    /// it stands for) the subst drive itself.
    Below { anchor: Anchor, node: NodeId },
    Host(usize),
}

/// What shows the folders of another folder apart from its own place: a
/// subst drive (index into `substs`) or a Quick access entry (index into
/// `favorites`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Anchor {
    Subst(u8),
    Favorite(u16),
}

/// Where a folder row stands: in its own place (`None`), or below an anchor.
type Via = Option<Anchor>;

impl Selection {
    fn at(node: NodeId, via: Via) -> Self {
        match via {
            None => Selection::Node(node),
            Some(anchor) => Selection::Below { anchor, node },
        }
    }
}

/// Where the tree shows a folder: in its own place, or below the Quick
/// access entry or the subst drive one went in by – as Explorer stays
/// there. Known by that entry's folder (the drive's root), so it holds
/// while others are pinned or unpinned; the app keeps it with each step
/// of the history and each Files panel (see [`FolderTree::reveal_in`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    Own,
    /// Below the Quick access entry for this folder.
    Favorite(std::path::PathBuf),
    /// Below the subst drive with this root (`S:\`).
    Subst(std::path::PathBuf),
}

/// A `subst` drive: among the drives of "This PC", as in Explorer, with
/// the folders of the folder it stands for below it.
struct Subst {
    /// `(S:) Projekte`, as in "This PC".
    label: String,
    /// `S:\`: for its icon and its place among the drives.
    root: std::path::PathBuf,
    /// The folder it stands for.
    target: std::path::PathBuf,
    /// That folder's node, once it is scanned.
    node: Option<NodeId>,
}


/// From how many entries in the folders unfolded a thread makes the rows
/// below Quick access: looking at them all (and sorting them) would hold
/// the window (below, it takes about a millisecond).
const THREAD_FROM: usize = 2_000;

/// What the rows below Quick access – the folders visited last, "This PC"
/// with what is unfolded, the network – are made from: taken from the
/// panel, so a thread can make them (see [`FolderTree::refresh`]).
struct Recipe {
    /// The node of each Quick access entry, once that part is scanned.
    favorites: Vec<Option<NodeId>>,
    /// The folders visited last, newest first (found already).
    visits: Vec<NodeId>,
    /// How many files changed lately are listed beside them.
    changed: usize,
    /// Each subst drive's root and the node of the folder it stands for.
    substs: Vec<(std::path::PathBuf, Option<NodeId>)>,
    expanded: HashSet<NodeId>,
    below_expanded: HashSet<(Anchor, NodeId)>,
    filter: Option<Arc<HashSet<NodeId>>>,
    matched: Option<Arc<HashMap<NodeId, Matched>>>,
    sections: Sections,
    /// The network's computers still being looked for.
    finding: bool,
    /// The values the value column is narrowed to (see `value_filter`):
    /// below the drives, a folder with another is left out, with all it
    /// holds.
    values: Option<Arc<HashSet<String>>>,
}

/// What the value filter compares for folder `id`: what the column beside
/// its name shows (see [`FolderTree::value_shown`]) in ranges – sizes,
/// file counts – or Explorer's date groups.
fn folder_value(tree: &TreeView, id: NodeId, by: SortBy, matched: Option<&HashMap<NodeId, Matched>>, today: chrono::NaiveDate) -> String {
    let node = tree.node(id);
    let found = || matched.and_then(|m| m.get(&id)).copied().unwrap_or_default();
    match by {
        SortBy::Name | SortBy::Size => value_filter::size_bucket(if matched.is_some() { found().bytes } else { node.size }),
        SortBy::OnDisk => value_filter::size_bucket(if matched.is_some() { found().allocated } else { node.allocated }),
        SortBy::Files => value_filter::count_bucket(if matched.is_some() { found().files } else { node.files }),
        SortBy::Modified => model::DateGroup::of(node.newest.max(node.modified), today).label().to_string(),
        SortBy::Created => model::DateGroup::of(node.created, today).label().to_string(),
    }
}

/// A thread making the rows.
struct Making {
    /// Asked for again meanwhile: made anew once it is done.
    again: bool,
    _task: Task<()>,
}

impl Recipe {
    /// How many entries making the rows looks at: those in every folder
    /// unfolded.
    fn size(&self, tree: &TreeView) -> usize {
        let held = |n: NodeId| tree.node(n).children().len();
        self.expanded.iter().map(|&n| held(n)).sum::<usize>()
            + self.below_expanded.iter().map(|&(_, n)| held(n)).sum::<usize>()
            + tree.network().map_or(0, held)
    }

    fn make(&self, tree: &TreeView) -> Vec<Row> {
        let mut rows = Vec::new();
        // Quick access: each entry and, unfolded, the folders below it –
        // apart from their own place (and not narrowed to the values of the
        // value column, which are those below the drives).
        for (ix, &top) in self.favorites.iter().enumerate() {
            rows.push(Row::Favorite(ix));
            let (Some(top), Ok(ix)) = (top, u16::try_from(ix)) else { continue };
            let anchor = Anchor::Favorite(ix);
            if self.below_expanded.contains(&(anchor, top)) {
                let children = subfolders(tree, top, self.filter.as_deref(), self.matched.as_deref(), self.sections.order);
                self.push_nodes(tree, &mut rows, children.into_iter().map(|c| (c, Some(anchor))).collect(), 2, false);
            }
        }
        // The folders visited last that are scanned (and still there),
        // but no drives (visited before they were left out); a group of
        // their own – beside them, the files changed last (see
        // `changes`), where they show; below them, those changed beyond.
        let recent: Vec<NodeId> = self
            .visits
            .iter()
            .copied()
            .filter(|&n| tree.node(n).is_dir() && !tree.node(n).removed && !is_drive_or_root(tree, n))
            .take(VISITS_SHOWN)
            .filter(|_| !self.sections.hidden.contains(&Section::Recent))
            .collect();
        let changes = !self.sections.hidden.contains(&Section::Changed);
        if !recent.is_empty() || changes {
            rows.push(Row::Separator);
            rows.push(Row::Heading(Section::Recent));
            if !self.sections.folded.contains(&Section::Recent) {
                let changed = if changes { self.changed.min(VISITS_SHOWN) } else { 0 };
                let more = (recent.len()..changed).map(|i| Row::Changed(i as u8));
                rows.extend(recent.into_iter().map(Row::Visit).chain(more));
            }
        }

        rows.push(Row::Separator);
        self.this_pc(tree, &mut rows);

        // Beside "This PC", as in Explorer: the network, its computers
        // and what of them is opened – in the same group.
        if let Some(network) = tree.network()
            && !self.sections.hidden.contains(&Section::Network)
        {
            rows.push(Row::Heading(Section::Network));
            if !self.sections.folded.contains(&Section::Network) {
                let computers = subfolders(tree, network, self.filter.as_deref(), self.matched.as_deref(), Order::default());
                let found = !computers.is_empty();
                self.push_nodes(tree, &mut rows, computers.into_iter().map(|c| (c, None)).collect(), 0, false);
                // While searching for files: only the computers with hits.
                if self.filter.is_none() && (!found || self.finding) {
                    rows.push(Row::FindComputers);
                }
            }
        }
        rows
    }

    /// "This PC" and, unfolded, its drives – the subst drives among them by
    /// their letter, as in Explorer – with what is unfolded below them.
    fn this_pc(&self, tree: &TreeView, rows: &mut Vec<Row>) {
        let root = tree.root();
        rows.push(Row::Node { node: root, depth: 0, via: None });
        if !self.expanded.contains(&root) {
            return;
        }
        let order = |path: &std::path::Path| path.to_string_lossy().to_uppercase();
        let mut drives: Vec<(NodeId, Via)> = subfolders(tree, root, self.filter.as_deref(), self.matched.as_deref(), self.sections.order)
            .into_iter()
            .map(|d| (d, None))
            .collect();
        for (ix, (subst_root, node)) in self.substs.iter().enumerate() {
            // While searching: only with hits below it.
            let Some(node) = node.filter(|n| self.filter.as_deref().is_none_or(|f| f.contains(n))) else { continue };
            let letter = order(subst_root);
            let at = drives
                .iter()
                .position(|&(d, via)| match via {
                    Some(Anchor::Subst(other)) => order(&self.substs[usize::from(other)].0) > letter,
                    _ => order(&tree.path(d)) > letter,
                })
                .unwrap_or(drives.len());
            drives.insert(at, (node, Some(Anchor::Subst(ix as u8))));
        }
        self.push_nodes(tree, rows, drives, 1, true);
    }

    /// Rows for `top` (at `depth`) and, where unfolded, the folders below
    /// them – narrowed to the values chosen if `by_value` (not on the
    /// network).
    fn push_nodes(&self, tree: &TreeView, rows: &mut Vec<Row>, top: Vec<(NodeId, Via)>, depth: u16, by_value: bool) {
        let today = chrono::Local::now().date_naive();
        let mut stack: Vec<(NodeId, u16, Via)> = top.into_iter().rev().map(|(n, via)| (n, depth, via)).collect();
        while let Some((node, depth, via)) = stack.pop() {
            rows.push(Row::Node { node, depth, via });
            let expanded = match via {
                None => self.expanded.contains(&node),
                Some(anchor) => self.below_expanded.contains(&(anchor, node)),
            };
            if expanded {
                let mut children = subfolders(tree, node, self.filter.as_deref(), self.matched.as_deref(), self.sections.order);
                if let (true, Some(values)) = (by_value, &self.values) {
                    let (by, matched) = (self.sections.order.by, self.matched.as_deref());
                    children.retain(|&c| values.contains(&folder_value(tree, c, by, matched, today)));
                }
                stack.extend(children.into_iter().rev().map(|c| (c, depth + 1, via)));
            }
        }
    }
}

pub struct FolderTree {
    tree: Option<SharedTree>,
    favorites: Vec<Favorite>,
    /// Node of each favorite, once that part of the drive is scanned.
    resolved: Vec<Option<NodeId>>,
    visits: Visits,
    /// The files changed last, newest first (at most [`VISITS_SHOWN`]),
    /// and the changes per second (see `changes`).
    changed: Vec<Recent>,
    rate: f64,
    /// Whether the window's Changes panel is open (its item in the menu
    /// of "Recently changed" is checked then).
    changes_panel: bool,
    sections: Sections,
    /// The remote hosts as listed.
    hosts: Vec<platzwart_remote::Profile>,
    nearby: Option<Entity<crate::nearby::Nearby>>,
    /// LocalSend's devices as listed.
    device_list: Vec<platzwart_localsend::Device>,
    _nearby: Option<Subscription>,
    expanded: HashSet<NodeId>,
    /// The subst drives, sorted among the drives by their letter.
    substs: Vec<Subst>,
    /// What is unfolded below them and below the Quick access entries (by
    /// anchor, the anchor's own folder included): apart from the folders
    /// in their own place.
    below_expanded: HashSet<(Anchor, NodeId)>,
    /// While searching: only folders on the way to a hit.
    filter: Option<Arc<HashSet<NodeId>>>,
    /// While searching: what of the matches lies below each folder – the
    /// sizes shown are those then.
    matched: Option<Arc<HashMap<NodeId, Matched>>>,
    rows: Vec<Row>,
    /// The rows below Quick access (see [`Recipe`]), the tree they were
    /// made for, and the thread making them anew.
    made: Vec<Row>,
    made_for: Option<(usize, platzwart_core::LensId)>,
    making: Option<Making>,
    /// From how many entries in the folders unfolded a thread makes them
    /// (and counts the value column's values).
    thread_from: usize,
    /// The values the value column is narrowed to (see [`Recipe`]); none
    /// any more when the folders are sorted by something else.
    values: Option<Arc<HashSet<String>>>,
    /// The value filter open, if any.
    value_popup: Option<Popup<()>>,
    /// How often a thread made them (for tests).
    thread_makes: usize,
    /// How often a thread counted the value column's values (for tests).
    #[cfg(test)]
    thread_counts: usize,
    /// Where the favorites, the subst drives' folders and the folders
    /// visited last were found: looked for again only once gone (see
    /// [`locate`]).
    found: HashMap<std::path::PathBuf, NodeId>,
    /// How often one of them was looked for (for tests).
    lookups: usize,
    /// While searching: whether a folder has subfolders with hits – asked
    /// whenever it is drawn, so kept until the rows are made anew.
    subfolders_seen: std::cell::RefCell<HashMap<NodeId, bool>>,
    selected: Option<Selection>,
    menu_target: Option<Row>,
    on_command: Option<CommandHandler>,
    on_drop: Option<DropHandler>,
    icons: Option<SharedIcons>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The letters typed to jump to a row.
    typing: TypeAhead,
}

impl FolderTree {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Tests start without favorites: without a settings file `load`
        // would seed the user's standard folders.
        let favorites = if cfg!(test) { Vec::new() } else { favorites::load() };
        // The sort button in the panel's tab row.
        let weak = cx.entity().downgrade();
        crate::panels::set_bar(
            cx.entity_id(),
            Rc::new(move |_, cx| match weak.upgrade() {
                Some(tree) => h_flex().child(value_filter_button(tree.clone(), cx)).child(sort_button(tree, cx)).into_any_element(),
                None => div().into_any_element(),
            }),
        );
        Self {
            tree: None,
            resolved: vec![None; favorites.len()],
            favorites,
            visits: Visits::load(),
            changed: Vec::new(),
            rate: 0.0,
            changes_panel: false,
            sections: Sections::load(),
            hosts: Vec::new(),
            nearby: None,
            device_list: Vec::new(),
            _nearby: None,
            expanded: HashSet::new(),
            substs: Vec::new(),
            below_expanded: HashSet::new(),
            filter: None,
            matched: None,
            rows: Vec::new(),
            made: Vec::new(),
            made_for: None,
            making: None,
            thread_from: THREAD_FROM,
            values: None,
            value_popup: None,
            thread_makes: 0,
            #[cfg(test)]
            thread_counts: 0,
            found: HashMap::new(),
            lookups: 0,
            subfolders_seen: Default::default(),
            selected: None,
            menu_target: None,
            on_command: None,
            on_drop: None,
            icons: None,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            typing: TypeAhead::default(),
        }
    }

    /// The files changed last (newest first) and the changes per second,
    /// as the activity has them now (see `changes`).
    pub fn set_activity(&mut self, mut changed: Vec<Recent>, rate: f64, cx: &mut Context<Self>) {
        changed.truncate(VISITS_SHOWN);
        if changed == self.changed && rate == self.rate {
            return;
        }
        let rows = changed.len() != self.changed.len();
        self.changed = changed;
        self.rate = rate;
        // As many rows as before: only drawn again.
        if rows {
            self.refresh(cx);
        } else {
            cx.notify();
        }
    }

    /// The files changed last, as shown (tests).
    #[cfg(test)]
    pub fn changed(&self) -> &[Recent] {
        &self.changed
    }

    /// Whether the window's Changes panel is open.
    pub fn set_changes_panel(&mut self, open: bool, cx: &mut Context<Self>) {
        self.changes_panel = open;
        cx.notify();
    }

    /// LocalSend's devices are listed (and follow it).
    pub fn set_nearby(&mut self, nearby: Entity<crate::nearby::Nearby>, cx: &mut Context<Self>) {
        self._nearby = Some(cx.observe(&nearby, |this, _, cx| this.refresh(cx)));
        self.nearby = Some(nearby);
    }

    fn devices(&self, cx: &App) -> Vec<platzwart_localsend::Device> {
        self.nearby.as_ref().map(|n| n.read(cx).devices().to_vec()).unwrap_or_default()
    }

    pub fn set_icons(&mut self, icons: SharedIcons) {
        self.icons = Some(icons);
    }

    pub fn set_handlers(&mut self, command: CommandHandler, drop: DropHandler) {
        self.on_command = Some(command);
        self.on_drop = Some(drop);
    }

    pub fn set_tree(&mut self, tree: SharedTree, cx: &mut Context<Self>) {
        let root = tree.borrow().root();
        self.expanded.clear();
        self.expanded.insert(root);
        self.below_expanded.clear();
        self.selected = Some(Selection::Node(root));
        self.filter = None;
        self.matched = None;
        self.tree = Some(tree);
        self.refresh(cx);
    }

    /// The drives as in "This PC": the subst drives among them are shown
    /// too (the others are the tree's own).
    pub fn set_drives(&mut self, drives: &[DriveInfo], cx: &mut Context<Self>) {
        let mut substs: Vec<Subst> = drives
            .iter()
            .filter_map(|drive| {
                let target = drive.subst_of.clone()?;
                Some(Subst { label: drive.label.clone(), root: drive.root.clone(), target, node: None })
            })
            .collect();
        substs.sort_by_key(|s| s.root.to_string_lossy().to_uppercase());
        substs.truncate(usize::from(u8::MAX));
        self.substs = substs;
        self.below_expanded.retain(|(anchor, _)| !matches!(anchor, Anchor::Subst(_)));
        if matches!(self.selected, Some(Selection::Below { anchor: Anchor::Subst(_), .. })) {
            self.selected = None;
        }
        self.refresh(cx);
    }

    /// Show only these folders (search hits and their ancestors), each with
    /// the size of the matches below it; or all, with their whole sizes.
    pub fn set_filter(
        &mut self,
        filter: Option<Arc<HashSet<NodeId>>>,
        matched: Option<Arc<HashMap<NodeId, Matched>>>,
        cx: &mut Context<Self>,
    ) {
        if let (Some(filter), Some(tree)) = (&filter, &self.tree) {
            // Open the way down to the folder all hits have in common, no
            // deeper: below it, the folders with hits show folded.
            let tree = tree.borrow();
            self.expanded.extend(common_root_path(&tree, filter));
        }
        self.filter = filter;
        self.matched = matched;
        self.refresh(cx);
    }

    pub fn order(&self) -> Order {
        self.sections.order
    }

    /// Sorts the folders anew (remembered).
    pub fn set_order(&mut self, order: Order, cx: &mut Context<Self>) {
        if self.sections.order != order {
            // The value column shows something else: its values mean nothing now.
            if self.sections.order.by != order.by {
                self.values = None;
                self.value_popup = None;
            }
            self.sections.order = order;
            self.sections.save();
            self.refresh(cx);
        }
    }

    /// The size shown for a folder: while searching, of its matches.
    fn size_shown(&self, tree: &TreeView, id: NodeId) -> u64 {
        match &self.matched {
            Some(matched) => matched.get(&id).map_or(0, |m| m.bytes),
            None => tree.node(id).size,
        }
    }

    /// What a folder takes on the drive, as shown: while searching, its matches.
    fn on_disk_shown(&self, tree: &TreeView, id: NodeId) -> u64 {
        match &self.matched {
            Some(matched) => matched.get(&id).map_or(0, |m| m.allocated),
            None => tree.node(id).allocated,
        }
    }

    /// What the column beside a folder's name shows: what the folders are
    /// sorted by – by name, the size. While searching, sizes and file
    /// counts are those of the matches.
    fn value_shown(&self, tree: &TreeView, id: NodeId) -> String {
        let node = tree.node(id);
        match self.sections.order.by {
            SortBy::Name | SortBy::Size => format::bytes(self.size_shown(tree, id)),
            SortBy::OnDisk => format::bytes(self.on_disk_shown(tree, id)),
            SortBy::Files => {
                let files = match &self.matched {
                    Some(matched) => matched.get(&id).map_or(0, |m| m.files),
                    None => node.files,
                };
                trn!(files, "{n} file", "{n} files")
            }
            SortBy::Modified => model::format_day(node.newest.max(node.modified)),
            SortBy::Created => model::format_day(node.created),
        }
    }

    /// Whether a folder has subfolders to show (while searching: with hits).
    fn has_subfolders(&self, tree: &TreeView, id: NodeId) -> bool {
        let node = tree.node(id);
        match &self.filter {
            // Kept: a folder of many files would be gone through each frame.
            Some(filter) => *self
                .subfolders_seen
                .borrow_mut()
                .entry(id)
                .or_insert_with(|| tree.live_children(id).any(|c| tree.node(c).is_dir() && filter.contains(&c))),
            None => node.dirs > 0 || node.state == DirState::Pending,
        }
    }

    // --- Quick access ----------------------------------------------------------

    pub fn pin(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        if self.favorites.iter().any(|f| f.path == path) {
            return;
        }
        self.favorites.push(favorites::for_path(path));
        favorites::save(&self.favorites);
        self.refresh(cx);
    }

    /// Unpins entry `ix`: what was unfolded below it goes, the entries after
    /// it keep theirs. Selected in it, the folder is selected in its own
    /// place instead.
    fn unpin(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.favorites.len() {
            return;
        }
        // Where the selection was inside it, if it was.
        let inside = match self.selected {
            Some(Selection::Favorite(f)) if f == ix => Some(self.resolved.get(ix).copied().flatten()),
            Some(Selection::Below { anchor: Anchor::Favorite(f), node }) if usize::from(f) == ix => Some(Some(node)),
            _ => None,
        };
        self.favorites.remove(ix);
        // Without a tree they are not looked for: fewer may be known.
        if ix < self.resolved.len() {
            self.resolved.remove(ix);
        }
        favorites::save(&self.favorites);
        // The entries after it move up one.
        let shift = |anchor: Anchor| match anchor {
            Anchor::Favorite(f) if usize::from(f) == ix => None,
            Anchor::Favorite(f) if usize::from(f) > ix => Some(Anchor::Favorite(f - 1)),
            other => Some(other),
        };
        self.below_expanded = self.below_expanded.iter().filter_map(|&(anchor, node)| Some((shift(anchor)?, node))).collect();
        self.selected = match self.selected {
            Some(Selection::Favorite(f)) if f > ix => Some(Selection::Favorite(f - 1)),
            Some(Selection::Below { anchor, node }) if inside.is_none() => shift(anchor).map(|anchor| Selection::Below { anchor, node }),
            _ if inside.is_some() => None,
            other => other,
        };
        match inside {
            Some(Some(node)) => self.reveal_in(node, &Place::Own, cx),
            _ => self.refresh(cx),
        }
    }

    fn pin_paths(&mut self, paths: impl IntoIterator<Item = std::path::PathBuf>, cx: &mut Context<Self>) {
        for path in paths.into_iter().filter(|p| p.is_dir()) {
            self.pin(&path, cx);
        }
    }

    // --- visited folders ------------------------------------------------------

    /// The app opened `node`: note it for "Recent folders" – drives (and
    /// "This PC") are not, they stand below anyway.
    pub fn record_visit(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let path = {
            let tree = tree.borrow();
            if is_drive_or_root(&tree, node) {
                return;
            }
            tree.path(node)
        };
        self.visits.record(&path, visits::now());
        self.visits.save();
        self.refresh(cx);
    }

    fn forget_visit(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let path = tree.borrow().path(node);
        self.visits.forget(&path);
        self.visits.save();
        if self.selected == Some(Selection::Visit(node)) {
            self.selected = None;
        }
        self.refresh(cx);
    }

    // --- rows -------------------------------------------------------------------

    /// Rebuild the visible rows from the (possibly grown) tree. What lies
    /// below Quick access is made from a [`Recipe`] – on a thread when the
    /// folders unfolded hold very many (meanwhile the rows as they were);
    /// Quick access and the places are the panel's own, at once.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.subfolders_seen.get_mut().clear();
        if let Some(shared) = self.tree.clone() {
            let tree = shared.borrow();
            // A new tree: the rows made for the old one mean nothing in it,
            // nor where things were found in it.
            if self.made_for != Some(shared.key()) {
                self.made_for = Some(shared.key());
                self.made.clear();
                self.making = None;
                self.found.clear();
            }
            // The folders visited last come and go: what was found for
            // them is not kept forever.
            if self.found.len() > 256 {
                self.found.clear();
            }
            // Folders that moved when the folder above them was listed again
            // stay open and selected.
            if self.expanded.iter().any(|&n| tree.moved(n).is_some()) {
                self.expanded = self.expanded.iter().map(|&n| tree.moved(n).unwrap_or(n)).collect();
            }
            if self.below_expanded.iter().any(|&(_, n)| tree.moved(n).is_some()) {
                self.below_expanded = self.below_expanded.iter().map(|&(a, n)| (a, tree.moved(n).unwrap_or(n))).collect();
            }
            if let Some(Selection::Node(node) | Selection::Visit(node) | Selection::Below { node, .. }) = &mut self.selected
                && let Some(moved) = tree.moved(*node)
            {
                *node = moved;
            }
            self.resolved = self.favorites.iter().map(|f| locate(&tree, &mut self.found, &mut self.lookups, &f.path)).collect();
            for subst in &mut self.substs {
                subst.node = locate(&tree, &mut self.found, &mut self.lookups, &subst.target)
                    .filter(|&n| tree.node(n).is_dir() && !tree.node(n).removed);
            }
            let recipe = self.recipe(&tree, cx);
            if let Some(making) = &mut self.making {
                making.again = true;
            } else if recipe.size(&tree) < self.thread_from {
                self.made = recipe.make(&tree);
            } else {
                drop(tree);
                self.make_on_thread(&shared, recipe, cx);
            }
        } else {
            self.made.clear();
        }
        self.assemble(cx);
    }

    /// What the rows below Quick access are made from, as things are.
    fn recipe(&mut self, tree: &TreeView, cx: &App) -> Recipe {
        let visits = self.visits.recent(VISITS_SHOWN * 3).into_iter().map(|v| v.path.clone()).collect::<Vec<_>>();
        Recipe {
            favorites: self.resolved.clone(),
            visits: visits.iter().filter_map(|path| locate(tree, &mut self.found, &mut self.lookups, path)).collect(),
            changed: self.changed.len(),
            substs: self.substs.iter().map(|s| (s.root.clone(), s.node)).collect(),
            expanded: self.expanded.clone(),
            below_expanded: self.below_expanded.clone(),
            filter: self.filter.clone(),
            matched: self.matched.clone(),
            sections: self.sections.clone(),
            finding: crate::index::Index::network_search(cx) != Search::Done,
            values: self.values.clone(),
        }
    }

    /// Opens the value column's filter at `at`: open at once, the values of
    /// the folders below the drives that the tree shows without it counted
    /// – on a thread when many are unfolded.
    fn open_value_filter(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        fn slot(tree: &mut FolderTree) -> &mut Option<Popup<()>> {
            &mut tree.value_popup
        }
        let by = self.sections.order.by;
        let chosen = self.values.as_deref().cloned();
        let apply = |tree: &mut Self, _, chosen: Chosen, cx: &mut Context<Self>| tree.set_values(chosen, cx);
        let mut popup = Popup::open((), by.label(), chosen, at, slot, apply, window, cx);
        if let Some(shared) = self.tree.clone() {
            let (mut recipe, size) = {
                let tree = shared.borrow();
                let recipe = self.recipe(&tree, cx);
                let size = recipe.size(&tree);
                (recipe, size)
            };
            recipe.values = None;
            let handle = shared.handle();
            let count = move || {
                let tree = handle.view();
                let mut rows = Vec::new();
                recipe.this_pc(&tree, &mut rows);
                let today = chrono::Local::now().date_naive();
                let below_drives = rows.iter().filter_map(|row| match row {
                    Row::Node { node, depth, .. } if *depth >= 2 => Some(folder_value(&tree, *node, by, recipe.matched.as_deref(), today)),
                    _ => None,
                });
                value_filter::count(below_drives)
            };
            let on_thread = size >= self.thread_from;
            #[cfg(test)]
            if on_thread {
                self.thread_counts += 1;
            }
            popup.count(on_thread, count, |counts| counts, cx);
        }
        self.value_popup = Some(popup);
        cx.notify();
    }

    fn set_values(&mut self, chosen: Chosen, cx: &mut Context<Self>) {
        self.values = chosen.map(Arc::new);
        self.refresh(cx);
        // The funnel in the tab row, which the dock draws.
        cx.refresh_windows();
    }

    /// Has a thread make the rows of `recipe` (one at a time: asked for
    /// again meanwhile, made anew once it is done).
    fn make_on_thread(&mut self, shared: &SharedTree, recipe: Recipe, cx: &mut Context<Self>) {
        let handle = shared.handle();
        let work = cx.background_executor().spawn(async move { recipe.make(&handle.view()) });
        let task = cx.spawn(async move |this, cx| {
            let made = work.await;
            this.update(cx, |this, cx| this.made_on_thread(made, cx)).ok();
        });
        self.making = Some(Making { again: false, _task: task });
        self.thread_makes += 1;
    }

    fn made_on_thread(&mut self, made: Vec<Row>, cx: &mut Context<Self>) {
        let Some(Making { again, .. }) = self.making.take() else { return };
        self.made = made;
        if again {
            self.refresh(cx);
        } else {
            self.assemble(cx);
        }
    }

    /// The rows: Quick access's heading, what was made (its entries and
    /// what lies below it), the places.
    fn assemble(&mut self, cx: &mut Context<Self>) {
        self.rows.clear();
        self.rows.push(Row::Heading(Section::Favorites));
        self.rows.extend(self.made.iter().copied());
        // Below "This PC", like the network in Explorer: the remote hosts and
        // LocalSend. They need no scan, so they are there before it.
        self.push_places(cx);
        cx.notify();
    }

    /// From how many folders in those unfolded on a thread makes the rows
    /// (for tests).
    #[cfg(test)]
    pub fn make_on_threads_from(&mut self, n: usize) {
        self.thread_from = n;
    }

    /// Whether a thread makes the rows now, and how often one did.
    #[cfg(test)]
    pub fn thread_making(&self) -> (bool, usize) {
        (self.making.is_some(), self.thread_makes)
    }

    /// Which row the folder `node` is (where it stands, not a visit; tests).
    #[cfg(test)]
    pub fn row_of(&self, node: NodeId) -> Option<usize> {
        self.rows.iter().position(|row| matches!(row, Row::Node { node: n, .. } if *n == node))
    }

    /// The folder of the row selected and where it is shown (tests).
    #[cfg(test)]
    pub fn selected_at(&self) -> (Option<NodeId>, Place) {
        (self.selected_folder(), self.place())
    }

    /// The value filter open, if any (tests).
    #[cfg(test)]
    fn value_filter(&self) -> Option<Entity<value_filter::ValueFilter>> {
        self.value_popup.as_ref().map(|popup| popup.filter().clone())
    }

    /// Whether the folder is unfolded where it stands.
    fn is_expanded(&self, node: NodeId, via: Via) -> bool {
        match via {
            None => self.expanded.contains(&node),
            Some(anchor) => self.below_expanded.contains(&(anchor, node)),
        }
    }

    /// The subst drive `node` is (the folder it stands for), if a row
    /// below `via` shows it.
    fn subst_drive(&self, node: NodeId, via: Via) -> Option<&Subst> {
        match via? {
            Anchor::Subst(drive) => self.substs.get(usize::from(drive)).filter(|s| s.node == Some(node)),
            Anchor::Favorite(_) => None,
        }
    }

    /// The folder `anchor` stands for, once that part is scanned.
    fn anchor_top(&self, anchor: Anchor) -> Option<NodeId> {
        match anchor {
            Anchor::Subst(drive) => self.substs.get(usize::from(drive))?.node,
            Anchor::Favorite(ix) => *self.resolved.get(usize::from(ix))?,
        }
    }

    /// The anchor `place` names, if it is still there.
    fn anchor_of(&self, place: &Place) -> Option<Anchor> {
        match place {
            Place::Own => None,
            Place::Favorite(path) => {
                let ix = self.favorites.iter().position(|f| f.path == *path)?;
                u16::try_from(ix).ok().map(Anchor::Favorite)
            }
            Place::Subst(root) => {
                let drive = self.substs.iter().position(|s| s.root == *root)?;
                u8::try_from(drive).ok().map(Anchor::Subst)
            }
        }
    }

    /// Where the row selected shows its folder (see [`Place`]): below the
    /// Quick access entry or subst drive it is in, else in its own place.
    pub fn place(&self) -> Place {
        let anchor = match self.selected {
            Some(Selection::Favorite(ix)) => u16::try_from(ix).ok().map(Anchor::Favorite),
            Some(Selection::Below { anchor, .. }) => Some(anchor),
            _ => None,
        };
        match anchor {
            Some(Anchor::Favorite(ix)) => self.favorites.get(usize::from(ix)).map_or(Place::Own, |f| Place::Favorite(f.path.clone())),
            Some(Anchor::Subst(drive)) => self.substs.get(usize::from(drive)).map_or(Place::Own, |s| Place::Subst(s.root.clone())),
            None => Place::Own,
        }
    }

    /// The selection on `node` below `anchor`: on a Quick access entry's
    /// own folder, the entry itself.
    fn select_below(&self, anchor: Anchor, node: NodeId) -> Selection {
        match anchor {
            Anchor::Favorite(ix) if self.anchor_top(anchor) == Some(node) => Selection::Favorite(usize::from(ix)),
            _ => Selection::Below { anchor, node },
        }
    }

    /// The rows of the remote hosts (and one to add another) and of
    /// LocalSend's devices.
    fn push_places(&mut self, cx: &mut Context<Self>) {
        self.hosts = crate::hosts::all();
        if !self.sections.hidden.contains(&Section::Remote) || !self.sections.hidden.contains(&Section::Nearby) {
            self.rows.push(Row::Separator);
        }
        if !self.sections.hidden.contains(&Section::Remote) {
            self.rows.push(Row::Heading(Section::Remote));
            if !self.sections.folded.contains(&Section::Remote) {
                self.rows.extend((0..self.hosts.len()).map(Row::Host));
                self.rows.push(Row::AddHost);
            }
        }
        if !self.sections.hidden.contains(&Section::Nearby) {
            self.rows.push(Row::Heading(Section::Nearby));
            if !self.sections.folded.contains(&Section::Nearby) {
                self.device_list = self.devices(cx);
                let count = self.device_list.len();
                if count == 0 {
                    self.rows.push(Row::StartNearby);
                } else {
                    self.rows.extend((0..count).map(Row::Device));
                }
            }
        }
    }

    fn row_index(&self, row: Row) -> Option<usize> {
        self.rows.iter().position(|&r| r == row)
    }

    pub(crate) fn node_row(&self, node: NodeId) -> Option<usize> {
        self.node_row_at(node, None)
    }

    /// The row of the folder where it stands: in its own place, or below a
    /// subst drive.
    fn node_row_at(&self, node: NodeId, via: Via) -> Option<usize> {
        self.rows.iter().position(|r| matches!(r, Row::Node { node: n, via: v, .. } if *n == node && *v == via))
    }

    /// The row `word` picks (see `type_ahead::pick`): first among the rows
    /// of the kind selected – favorites, visited folders, the folders of the
    /// tree, hosts –, else among all.
    fn row_named(&self, word: &str) -> Option<usize> {
        let tree = self.tree.as_ref()?.borrow();
        let names: Vec<(u8, &str)> = self
            .rows
            .iter()
            .map(|row| match *row {
                Row::Favorite(ix) => (1, self.favorites.get(ix).map_or("", |f| f.label.as_str())),
                Row::Visit(node) => (2, tree.display_name(node)),
                Row::Node { node, via, .. } => (3, self.subst_drive(node, via).map_or_else(|| tree.display_name(node), |s| s.label.as_str())),
                Row::Host(ix) => (4, self.hosts.get(ix).map_or("", |h| h.name.as_str())),
                Row::Heading(_) | Row::Changed(_) | Row::AddHost | Row::StartNearby | Row::Device(_) | Row::FindComputers | Row::Separator => (0, ""),
            })
            .collect();
        let current = self.selected_row();
        let kind = current.map(|row| names[row].0);
        let of_kind = names.iter().map(|&(k, name)| if Some(k) == kind { name } else { "" });
        type_ahead::pick(word, of_kind, current).or_else(|| type_ahead::pick(word, names.iter().map(|&(_, name)| name), current))
    }

    fn selected_row(&self) -> Option<usize> {
        match self.selected? {
            Selection::Favorite(ix) => self.row_index(Row::Favorite(ix)),
            Selection::Visit(node) => self.row_index(Row::Visit(node)),
            Selection::Node(node) => self.node_row(node),
            Selection::Below { anchor, node } => self.node_row_at(node, Some(anchor)),
            Selection::Host(ix) => self.row_index(Row::Host(ix)),
        }
    }

    /// Folds or unfolds the folder where it stands (below a subst drive or
    /// a Quick access entry apart from its own place).
    fn toggle(&mut self, node: NodeId, via: Via, cx: &mut Context<Self>) {
        let unfolded = match via {
            None => !self.expanded.remove(&node) && self.expanded.insert(node),
            Some(anchor) => !self.below_expanded.remove(&(anchor, node)) && self.below_expanded.insert((anchor, node)),
        };
        if unfolded {
            cx.emit(FolderEvent::Unfolded(node));
        }
        self.refresh(cx);
    }

    fn activate_row(&mut self, row: Row, cx: &mut Context<Self>) {
        match row {
            Row::Heading(_) | Row::Separator => {}
            Row::Host(ix) => {
                self.selected = Some(Selection::Host(ix));
                if let Some(host) = self.hosts.get(ix) {
                    cx.emit(FolderEvent::Host(host.name.clone()));
                }
                cx.notify();
            }
            Row::AddHost => cx.emit(FolderEvent::NewHost),
            Row::StartNearby => cx.emit(FolderEvent::StartNearby),
            Row::Device(_) => {}
            // Opened, the network looks for its computers.
            Row::FindComputers => {
                if let Some(network) = self.tree.as_ref().and_then(|t| t.borrow().network()) {
                    self.selected = Some(Selection::Node(network));
                    cx.emit(FolderEvent::Selected(network));
                    cx.notify();
                }
            }
            Row::Visit(node) => {
                self.selected = Some(Selection::Visit(node));
                cx.emit(FolderEvent::Shortcut(node));
                cx.notify();
            }
            Row::Changed(ix) => self.show_changed(usize::from(ix), cx),
            Row::Favorite(ix) => {
                self.selected = Some(Selection::Favorite(ix));
                if let Some(Some(node)) = self.resolved.get(ix) {
                    cx.emit(FolderEvent::Selected(*node));
                }
                cx.notify();
            }
            Row::Node { node, via: None, .. } => {
                if self.selected != Some(Selection::Node(node)) {
                    self.reveal(node, cx);
                    cx.emit(FolderEvent::Selected(node));
                }
            }
            // Below a subst drive or a Quick access entry: selected there,
            // not in its own place. A subst drive itself opens like one in
            // "This PC" (no visit).
            Row::Node { node, via: Some(anchor), .. } => {
                let selection = Selection::Below { anchor, node };
                if self.selected != Some(selection) {
                    self.selected = Some(selection);
                    let event = if self.subst_drive(node, Some(anchor)).is_some() { FolderEvent::Shortcut(node) } else { FolderEvent::Selected(node) };
                    cx.emit(event);
                    cx.notify();
                }
            }
        }
    }

    /// Shows `node` where the row selected shows its folder (see
    /// [`reveal_in`](Self::reveal_in)).
    pub fn reveal(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let place = self.place();
        self.reveal_in(node, &place, cx);
    }

    /// Expand the ancestors of `node`, select it and scroll to it, without
    /// emitting an event: below the Quick access entry or subst drive
    /// `place` names if it lies inside it (as Explorer stays on the entry
    /// one went in by), else in its own place.
    pub fn reveal_in(&mut self, node: NodeId, place: &Place, cx: &mut Context<Self>) {
        if let Some(anchor) = self.anchor_of(place)
            && self.reveal_below(node, anchor, cx)
        {
            return;
        }
        if let Some(tree) = &self.tree {
            let tree = tree.borrow();
            let parents: Vec<_> = tree.ancestors_and_self(node).skip(1).collect();
            self.expanded.extend(parents);
            // In the network: its section unfolded.
            if tree.network_depth(node).is_some_and(|depth| depth > 0) && self.sections.folded.remove(&Section::Network) {
                self.sections.save();
            }
        }
        self.selected = Some(Selection::Node(node));
        self.refresh(cx);
        if let Some(row) = self.node_row(node) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    /// Within the folder `anchor` (a subst drive or a Quick access entry)
    /// stands for: `node` is shown and selected below it, the way down
    /// unfolded there. False if it lies elsewhere.
    fn reveal_below(&mut self, node: NodeId, anchor: Anchor, cx: &mut Context<Self>) -> bool {
        let (Some(top), Some(tree)) = (self.anchor_top(anchor), self.tree.clone()) else { return false };
        let above: Vec<NodeId> = {
            let tree = tree.borrow();
            if !tree.ancestors_and_self(node).any(|a| a == top) {
                return false;
            }
            match node == top {
                true => Vec::new(),
                false => tree.ancestors_and_self(node).skip(1).take_while(|&a| a != top).chain([top]).collect(),
            }
        };
        self.below_expanded.extend(above.into_iter().map(|a| (anchor, a)));
        self.selected = Some(self.select_below(anchor, node));
        self.refresh(cx);
        if let Some(row) = self.selected_row() {
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        true
    }

    /// The folder of the row selected (not "This PC", not a host).
    fn selected_folder(&self) -> Option<NodeId> {
        match self.selected? {
            Selection::Favorite(ix) => *self.resolved.get(ix)?,
            Selection::Visit(node) => Some(node),
            Selection::Node(node) => (node != 0).then_some(node),
            Selection::Below { node, .. } => Some(node),
            Selection::Host(_) => None,
        }
    }

    /// Whether a subst drive itself is selected (not a folder below it).
    fn subst_drive_selected(&self) -> bool {
        matches!(self.selected, Some(Selection::Below { anchor, node }) if self.subst_drive(node, Some(anchor)).is_some())
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The value filter open: the keys are its own.
        if self.value_popup.is_some() {
            return;
        }
        let Some(tree) = self.tree.clone() else { return };
        // Ctrl+C / X / V, Del (Shift+Del: for good) and F2: the folder
        // selected, as in the Files panel.
        if let Some(command) = crate::model::command_for_key(&event.keystroke) {
            // On a subst drive only pasting: the rest would hit the folder
            // it stands for, not the drive.
            let allowed = matches!(command, Command::Paste | Command::MoveHere) || !self.subst_drive_selected();
            if let (Some(node), Some(handler), true) = (self.selected_folder(), self.on_command.clone(), allowed) {
                // Deferred: the handler updates other views and may update this one.
                window.defer(cx, move |window, cx| handler(command, node, window, cx));
                cx.stop_propagation();
            }
            return;
        }
        // Letters (and a space within a word): to the first row starting so.
        let now = std::time::Instant::now();
        if let Some(text) = type_ahead::typed(&event.keystroke, self.typing.in_progress(now)) {
            let word = self.typing.push(text, now).to_owned();
            if let Some(target) = self.row_named(&word) {
                self.activate_row(self.rows[target], cx);
                self.scroll.scroll_to_item(target, ScrollStrategy::Center);
            }
            cx.stop_propagation();
            return;
        }
        // Any other key ends the word.
        self.typing.clear();
        let current = self.selected_row();
        let last = self.rows.len().saturating_sub(1);
        let selected_node = match self.selected {
            Some(Selection::Node(n)) => Some((n, None)),
            Some(Selection::Below { anchor, node }) => Some((node, Some(anchor))),
            // A Quick access entry unfolds like its folder, there.
            Some(Selection::Favorite(ix)) => {
                let anchor = u16::try_from(ix).ok().map(Anchor::Favorite);
                anchor.and_then(|a| Some((self.anchor_top(a)?, Some(a))))
            }
            _ => None,
        };
        let target = match event.keystroke.key.as_str() {
            "down" => current.map_or(1, |r| (r + 1).min(last)),
            "up" => current.map_or(1, |r| r.saturating_sub(1).max(1)),
            "home" => 1,
            "end" => last,
            "pagedown" => current.map_or(1, |r| (r + 20).min(last)),
            "pageup" => current.map_or(1, |r| r.saturating_sub(20).max(1)),
            "right" => {
                let Some((node, via)) = selected_node else { return };
                if !self.is_expanded(node, via) {
                    self.toggle(node, via, cx);
                    cx.stop_propagation();
                    return;
                }
                let children = subfolders(&tree.borrow(), node, self.filter.as_deref(), self.matched.as_deref(), self.sections.order);
                // The first shown: the value filter may leave some out.
                match children.iter().find_map(|&c| self.node_row_at(c, via)) {
                    Some(row) => row,
                    None => return,
                }
            }
            "left" => {
                let Some((node, via)) = selected_node else { return };
                if self.is_expanded(node, via) && node != tree.borrow().root() {
                    self.toggle(node, via, cx);
                    cx.stop_propagation();
                    return;
                }
                // From a subst drive up to "This PC"; below a Quick access
                // entry up to the entry, no further.
                let parent = tree.borrow().node(node).parent;
                let parent = match via {
                    _ if self.subst_drive(node, via).is_some() => self.node_row(tree.borrow().root()),
                    Some(anchor @ Anchor::Favorite(ix)) => match self.anchor_top(anchor) {
                        Some(top) if top == node => None,
                        Some(top) if top == parent => self.row_index(Row::Favorite(usize::from(ix))),
                        _ => self.node_row_at(parent, via),
                    },
                    _ => self.node_row_at(parent, via),
                };
                match parent {
                    Some(row) => row,
                    None => return,
                }
            }
            _ => return,
        };
        // Past separators and headings, the way the key went (Home goes
        // down to the first row that takes the selection, End up to the
        // last); where there is none that way, the other way.
        let back = matches!(event.keystroke.key.as_str(), "up" | "pageup" | "end");
        let takes = |ix: &usize| self.rows.get(*ix).is_some_and(|row| row.takes_selection());
        let ahead = if back { (0..=target).rev().find(takes) } else { (target..self.rows.len()).find(takes) };
        let behind = || if back { (target..self.rows.len()).find(takes) } else { (0..=target).rev().find(takes) };
        let Some(target) = ahead.or_else(behind) else { return };
        if let Some(row) = self.rows.get(target).copied() {
            self.activate_row(row, cx);
            self.scroll.scroll_to_item(target, ScrollStrategy::Center);
        }
        cx.stop_propagation();
    }

    // --- rendering ----------------------------------------------------------------

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tree = self.tree.clone();
        let tree = tree.as_ref().map(|t| t.borrow());
        // Beside the visited folders, the files changed last: the first row
        // below the heading the newest.
        let recent_at = self.row_index(Row::Heading(Section::Recent));
        let changed_at = |ix: usize| ix.checked_sub(recent_at? + 1);
        range
            .filter_map(|ix| self.rows.get(ix).copied().map(|row| (ix, row)))
            .map(|(ix, row)| match (row, &tree) {
                (Row::Heading(Section::Favorites), _) => self.render_header(cx),
                (Row::Heading(Section::Recent), _) => self.render_recent_heading(ix, cx),
                (Row::Heading(section), _) => self.render_heading(ix, section, cx),
                (Row::Visit(node), Some(tree)) => {
                    let visit = self.render_visit(tree, ix, node, cx);
                    self.beside_changed(ix, Some(visit), changed_at(ix), cx)
                }
                (Row::Changed(changed), _) => self.beside_changed(ix, None, Some(usize::from(changed)), cx),
                (Row::Favorite(fav), tree) => self.render_favorite(tree.as_ref(), ix, fav, cx),
                (Row::Node { node, depth, via }, Some(tree)) => self.render_node(tree, ix, node, depth, via, cx),
                (Row::Visit(_) | Row::Node { .. }, None) => div().into_any_element(),
                (Row::Host(host), _) => self.render_host(ix, host, cx),
                (Row::AddHost, _) => self.render_add_host(ix, cx),
                (Row::StartNearby, _) => self.render_start_nearby(ix, cx),
                (Row::Device(device), _) => self.render_device(ix, device, cx),
                (Row::FindComputers, _) => self.render_find_computers(ix, cx),
                (Row::Separator, _) => self.render_separator(ix, cx),
            })
            .collect()
    }

    /// A thin line across the panel in a row of its own, as Explorer sets its
    /// groups apart.
    fn render_separator(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let line = cx.theme().border;
        h_flex()
            .id(("folder-separator", ix))
            .debug_selector(move || format!("folder-separator-{ix}"))
            .h(crate::zoom::scaled(ROW_HEIGHT, cx))
            .w_full()
            .pl_2()
            .pr(Scrollbar::width() + px(4.))
            .child(div().debug_selector(move || format!("folder-separator-line-{ix}")).h(px(1.)).flex_1().bg(line))
            // A right click here is on no row: not on the one right-clicked
            // before.
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Separator)))
            .into_any_element()
    }

    fn row_base(&self, ix: usize, selected: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let lines = crate::lines::enabled(cx);
        let theme = cx.theme();
        h_flex()
            .id(("folder-row", ix))
            .debug_selector(move || format!("folder-row-{ix}"))
            .h(crate::zoom::scaled(ROW_HEIGHT, cx))
            .w_full()
            .when(lines, |this| this.border_b_1().border_color(theme.table_row_border))
            // Room for the scrollbar, which lies over the rows' right end.
            .pr(Scrollbar::width() + px(4.))
            .gap_1p5()
            .when(selected, |this| this.bg(theme.list_active))
            .when(!selected, |this| this.hover(|s| s.bg(theme.list_hover)))
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, accent) = (theme.muted_foreground, theme.list_active);
        self.row_base(0, false, cx)
            .pl_2()
            .text_xs()
            .text_color(muted)
            .child(Icon::new(IconName::Star).xsmall())
            .child(tr!("Quick access — drag folders here to pin them"))
            // Its own menu target, so a right click here never acts on the
            // row right-clicked before.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Heading(Section::Favorites))),
            )
            .drag_over::<DragEntries>(move |style, _, _, _| style.bg(accent))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(accent))
            .on_drop(cx.listener(|this, entries: &DragEntries, _, cx| {
                let paths: Vec<_> = entries.paths().iter().filter(|(_, d)| *d).map(|(p, _)| p.clone()).collect();
                this.pin_paths(paths, cx);
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.pin_paths(paths.paths().iter().cloned(), cx);
            }))
            .into_any_element()
    }

    /// A section's heading ("Recent folders", "Network" …): a click folds
    /// or unfolds it.
    fn render_heading(&self, ix: usize, section: Section, cx: &mut Context<Self>) -> AnyElement {
        let icon = match section {
            Section::Remote => IconName::Server,
            Section::Nearby => IconName::Wifi,
            Section::Network => IconName::Network,
            _ => IconName::Clock,
        };
        let folded = self.sections.folded.contains(&section);
        let muted = cx.theme().muted_foreground;
        self.row_base(ix, false, cx)
            .pl_2()
            .text_xs()
            .text_color(muted)
            .cursor_pointer()
            .child(div().w(px(10.)).child(if folded { "▸" } else { "▾" }))
            .child(Icon::new(icon).xsmall())
            .child(section.label())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| this.toggle_section(section, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Heading(section))),
            )
            .into_any_element()
    }

    fn render_host(&self, ix: usize, host: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(profile) = self.hosts.get(host) else { return div().into_any_element() };
        let selected = self.selected == Some(Selection::Host(host));
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        self.row_base(ix, selected, cx)
            .pl(crate::zoom::scaled(6. + INDENT, cx))
            .child(Icon::new(IconName::Server).small().text_color(muted))
            .child(div().flex_shrink_0().text_color(fg).child(profile.name.clone()))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_xs().text_color(muted).child(profile.address()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.activate_row(Row::Host(host), cx);
                }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Host(host))))
            .into_any_element()
    }

    fn render_add_host(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        self.row_base(ix, false, cx)
            .pl(crate::zoom::scaled(6. + INDENT, cx))
            .text_xs()
            .text_color(muted)
            .cursor_pointer()
            .child(Icon::new(IconName::Plus).xsmall())
            .child(tr!("Add a host (SFTP, SCP) …"))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.activate_row(Row::AddHost, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::AddHost)))
            .into_any_element()
    }

    fn render_start_nearby(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let (running, failed, name) = self
            .nearby
            .as_ref()
            .map_or((false, None, None), |n| (n.read(cx).is_running(), n.read(cx).failed.clone(), n.read(cx).name()));
        let text = match (running, failed) {
            (_, Some(error)) => tr!("LocalSend could not start: {error}", error = error),
            (true, None) => tr!("Searching … – visible as “{name}”; open LocalSend on the other device", name = name.unwrap_or_default()),
            (false, None) => tr!("Find devices nearby (LocalSend) …").to_string(),
        };
        self.row_base(ix, false, cx)
            .pl(crate::zoom::scaled(6. + INDENT, cx))
            .text_xs()
            .text_color(muted)
            .cursor_pointer()
            .child(Icon::new(if running { IconName::RefreshCw } else { IconName::Wifi }).xsmall())
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(text))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.activate_row(Row::StartNearby, cx)))
            .into_any_element()
    }

    fn render_find_computers(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let search = crate::index::Index::network_search(cx);
        let text = match search {
            Search::NotYet => tr!("Search the network for computers …").to_string(),
            Search::Running => tr!("Searching the network …").to_string(),
            Search::Done => tr!("No computers found – type a name like {example} into the address bar", example = r"\\NAS"),
        };
        self.row_base(ix, false, cx)
            .pl(crate::zoom::scaled(6. + INDENT, cx))
            .text_xs()
            .text_color(muted)
            .cursor_pointer()
            .child(Icon::new(if search == Search::Running { IconName::RefreshCw } else { IconName::Search }).xsmall())
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(text))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.activate_row(Row::FindComputers, cx)))
            .into_any_element()
    }

    fn render_device(&self, ix: usize, device: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(found) = self.device_list.get(device).cloned() else { return div().into_any_element() };
        let theme = cx.theme();
        let (fg, muted, accent) = (theme.foreground, theme.muted_foreground, theme.list_active);
        let icon = match found.info.device_type.as_deref() {
            Some("mobile") => IconName::Smartphone,
            _ => IconName::Monitor,
        };
        let model = found.info.device_model.clone().unwrap_or_default();
        let (fingerprint, fingerprint2) = (found.info.fingerprint.clone(), found.info.fingerprint.clone());
        self.row_base(ix, false, cx)
            .pl(crate::zoom::scaled(6. + INDENT, cx))
            .child(Icon::new(icon).small().text_color(muted))
            .child(div().flex_shrink_0().text_color(fg).child(found.info.alias.clone()))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_xs().text_color(muted).child(model))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Device(device))))
            .drag_over::<DragEntries>(move |style, _, _, _| style.bg(accent))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(accent))
            .on_drop(cx.listener(move |_, entries: &DragEntries, _, cx| {
                let paths = entries.paths().iter().map(|(p, _)| p.clone()).collect();
                cx.emit(FolderEvent::SendTo { device: fingerprint.clone(), paths });
            }))
            .on_drop(cx.listener(move |_, paths: &ExternalPaths, _, cx| {
                cx.emit(FolderEvent::SendTo { device: fingerprint2.clone(), paths: paths.paths().to_vec() });
            }))
            .tooltip(move |window, cx| Tooltip::new(tr!("Drop files here to send them – or right-click to send the selection")).build(window, cx))
            .into_any_element()
    }

    fn toggle_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if !self.sections.folded.remove(&section) {
            self.sections.folded.insert(section);
        }
        self.sections.save();
        self.refresh(cx);
    }

    /// Whether a section of visited folders is shown (it can be hidden).
    pub fn shows(&self, section: Section) -> bool {
        !self.sections.hidden.contains(&section)
    }

    pub fn set_shown(&mut self, section: Section, shown: bool, cx: &mut Context<Self>) {
        if shown {
            self.sections.hidden.remove(&section);
        } else {
            self.sections.hidden.insert(section);
        }
        self.sections.save();
        self.refresh(cx);
    }

    fn render_visit(&self, tree: &TreeView, ix: usize, node: NodeId, cx: &mut Context<Self>) -> Stateful<Div> {
        let image = self.icons.as_ref().and_then(|i| IconCache::for_node(i, tree, node, false, cx));
        let selected = self.selected == Some(Selection::Visit(node));
        let path = tree.path(node).display().to_string();
        let drag = DragEntries::from_nodes(tree, vec![node]);
        let fg = cx.theme().foreground;
        let primary = cx.theme().primary;
        self.row_base(ix, selected, cx)
            .pl(crate::zoom::scaled(6. + INDENT, cx))
            .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx))
            .child(icons::icon_element(image, model::icon_for(tree, node, false), primary))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(fg)
                    .child(tree.display_name(node).to_string()),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    // A drag with the right button starts: it opens nothing.
                    if crate::right_drag::starting() {
                        return;
                    }
                    this.focus.focus(window, cx);
                    this.activate_row(Row::Visit(node), cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Visit(node))),
            )
            // Into Quick access to pin it – or anywhere a folder goes.
            .on_drag(drag, |entries, grabbed, _, cx| cx.new(|_| DragPreview::at_pointer(entries.label(), grabbed)))
            .external_drag_payload(|entries: &DragEntries, _, _| entries.payload())
            // Dragged with the right button: a menu asks at the drop.
            .capture_any_mouse_down(crate::right_drag::press)
    }

    /// A row of the recent folders' section where the column "Recently
    /// changed" shows: the visited folder (if any) on the left, on the
    /// right the file changed last at place `changed` (if any).
    fn beside_changed(&self, ix: usize, visit: Option<Stateful<Div>>, changed: Option<usize>, cx: &mut Context<Self>) -> AnyElement {
        let visits = self.shows(Section::Recent);
        if !self.shows(Section::Changed) {
            return visit.map_or_else(|| div().into_any_element(), IntoElement::into_any_element);
        }
        let file = changed.and_then(|place| self.changed.get(place).cloned().map(|recent| (place, recent)));
        let changed = match file {
            Some((place, recent)) => self.render_changed(place, recent, !visits, cx),
            None => div().flex_1().min_w(px(0.)).into_any_element(),
        };
        h_flex()
            .id(("recent-row", ix))
            .h(crate::zoom::scaled(ROW_HEIGHT, cx))
            .w_full()
            // Room for the scrollbar, which lies over the rows' right end.
            .pr(Scrollbar::width() + px(4.))
            .when(visits, |this| {
                // Each half draws its own line and hover; the folder's
                // keeps its row's name, so tests and drags find it.
                let half = visit.map_or_else(|| div().into_any_element(), |visit| visit.pr(px(4.)).into_any_element());
                this.child(div().flex_1().min_w(px(0.)).h_full().child(half))
            })
            .child(changed)
            .into_any_element()
    }

    /// The file changed last at `place` in the column "Recently changed": a
    /// click shows it in its folder. `whole`: the column has the row to
    /// itself (the recent folders are hidden).
    fn render_changed(&self, place: usize, recent: Recent, whole: bool, cx: &mut Context<Self>) -> AnyElement {
        let lines = crate::lines::enabled(cx);
        let theme = cx.theme();
        let (fg, primary, hover, line) = (theme.foreground, theme.primary, theme.list_hover, theme.table_row_border);
        let image = self.icons.as_ref().and_then(|icons| IconCache::for_file(icons, &recent.path, cx));
        let name = recent.path.file_name().map_or_else(|| recent.path.display().to_string(), |name| name.to_string_lossy().into_owned());
        let at = recent.at.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let tip = format!("{}\n{}", recent.path.display(), tr!("Changed {time}", time = model::format_date(at)));
        h_flex()
            .id(("changed-file", place))
            .debug_selector(move || format!("changed-file-{place}"))
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .gap_1p5()
            .when(whole, |this| this.pl(crate::zoom::scaled(6. + INDENT, cx)))
            .when(!whole, |this| this.pl_1())
            .when(lines, |this| this.border_b_1().border_color(line))
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .child(icons::icon_element(image, IconName::File, primary))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(fg).child(name))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.show_changed(place, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Changed(place as u8))),
            )
            .into_any_element()
    }

    /// The file changed last at `place`: shown in its folder.
    fn show_changed(&mut self, place: usize, cx: &mut Context<Self>) {
        if let Some(recent) = self.changed.get(place) {
            cx.emit(FolderEvent::ShowFile(recent.path.clone()));
        }
    }

    /// The heading of the recent folders where the column "Recently
    /// changed" shows: on the left (the arrow, and the title where the
    /// recent folders show) a click folds both; on the right "Recently
    /// changed" – with the changes per second, where asked for – opens or
    /// closes the Changes panel, and its options.
    fn render_recent_heading(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        if !self.shows(Section::Changed) {
            return self.render_heading(ix, Section::Recent, cx);
        }
        let visits = self.shows(Section::Recent);
        let folded = self.sections.folded.contains(&Section::Recent);
        let hover = cx.theme().list_hover;
        let rate = crate::changes::options(cx).rate.then(|| crate::changes::rate_text(self.rate));
        let tip = if self.changes_panel { tr!("Close the Changes panel") } else { tr!("Open the Changes panel: every file changed since, how often, by which process") };
        let fold = h_flex()
            .id("recent-fold")
            .debug_selector(|| "recent-fold".into())
            .h_full()
            .gap_1p5()
            .pl_2()
            .when(visits, |this| this.flex_1().min_w(px(0.)))
            .cursor_pointer()
            .child(div().w(px(10.)).flex_shrink_0().child(if folded { "▸" } else { "▾" }))
            .when(visits, |this| {
                this.child(Icon::new(IconName::Clock).xsmall())
                    .child(div().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(Section::Recent.label()))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.toggle_section(Section::Recent, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Heading(Section::Recent))),
            );
        let title = h_flex()
            .id("changed-title")
            .debug_selector(|| "changed-title".into())
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .gap_1p5()
            .pl_1()
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .child(Icon::new(IconName::FilePen).xsmall())
            .child(div().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(Section::Changed.label()))
            .children(rate.map(|rate| div().debug_selector(|| "changed-rate".into()).flex_shrink_0().whitespace_nowrap().child(rate)))
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| cx.emit(FolderEvent::ChangesPanel(!this.changes_panel))),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Heading(Section::Changed))),
            );
        let weak = cx.entity().downgrade();
        let panel = self.changes_panel;
        let options = Button::new("changes-options")
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::Settings))
            .tooltip(tr!("Options of “Recently changed”"))
            .dropdown_menu(move |menu, _, cx| changes_menu(menu, weak.clone(), panel, crate::changes::options(cx)));
        let muted = cx.theme().muted_foreground;
        self.row_base(ix, false, cx).gap_1().text_xs().text_color(muted).child(fold).child(title).child(options).into_any_element()
    }

    /// A Quick access entry: ▸ (or a double-click, →) unfolds its folders
    /// below it, as a folder of the tree.
    fn render_favorite(&self, tree: Option<&TreeView>, ix: usize, fav: usize, cx: &mut Context<Self>) -> AnyElement {
        // Rows made before it was unpinned may still show a moment.
        let Some(favorite) = self.favorites.get(fav) else { return div().into_any_element() };
        let resolved = self.resolved.get(fav).copied().flatten();
        let fav_icon = self.icons.as_ref().and_then(|i| IconCache::path_icon(i, &favorite.path, cx));
        let selected = self.selected == Some(Selection::Favorite(fav));
        // Unfolded, its folder shows below it, apart from its own place.
        let unfold = match (resolved, u16::try_from(fav)) {
            (Some(node), Ok(at)) => Some((node, Anchor::Favorite(at))),
            _ => None,
        };
        let disclosure = match unfold {
            Some((node, anchor)) if tree.is_some_and(|t| self.has_subfolders(t, node)) => {
                if self.is_expanded(node, Some(anchor)) { "▾" } else { "▸" }
            }
            _ => "",
        };
        // Beside its name, as beside any folder: its size (or what the
        // folders are sorted by) – once that part is scanned.
        let value = resolved.zip(tree).map(|(node, tree)| self.value_column(tree, ix, node, cx));
        let theme = cx.theme();
        let (fg, muted, accent, primary) = (theme.foreground, theme.muted_foreground, theme.list_active, theme.primary);
        self.row_base(ix, selected, cx)
            .pl(crate::zoom::scaled(6. + INDENT, cx))
            .child(
                div()
                    .id(("favorite-disclosure", ix))
                    .debug_selector(move || format!("favorite-disclosure-{fav}"))
                    .w(px(10.))
                    .flex_shrink_0()
                    .text_color(muted)
                    .child(disclosure)
                    .when_some(unfold.filter(|_| !disclosure.is_empty()), |this, (node, anchor)| {
                        this.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                this.focus.focus(window, cx);
                                this.toggle(node, Some(anchor), cx);
                                cx.stop_propagation();
                            }),
                        )
                    }),
            )
            .child(icons::icon_element(fav_icon, IconName::Folder, primary))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(if resolved.is_some() { fg } else { muted })
                    .child(favorite.label.clone()),
            )
            .children(value)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    match unfold {
                        Some((node, anchor)) if event.click_count >= 2 => this.toggle(node, Some(anchor), cx),
                        _ => this.activate_row(Row::Favorite(fav), cx),
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, _, _| this.menu_target = Some(Row::Favorite(fav))),
            )
            .drag_over::<DragEntries>(move |style, _, _, _| style.bg(accent))
            .on_drop(cx.listener(|this, entries: &DragEntries, _, cx| {
                let paths: Vec<_> = entries.paths().iter().filter(|(_, d)| *d).map(|(p, _)| p.clone()).collect();
                this.pin_paths(paths, cx);
            }))
            .into_any_element()
    }

    fn render_node(
        &self,
        tree: &TreeView,
        ix: usize,
        node_id: NodeId,
        depth: u16,
        via: Via,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node = tree.node(node_id);
        let selected = self.selected == Some(Selection::at(node_id, via));
        let expanded = self.is_expanded(node_id, via);
        // A subst drive: shown as a drive, with the folder it stands for.
        let subst = self.subst_drive(node_id, via).map(|s| (s.label.clone(), s.root.clone(), s.target.display().to_string()));
        let expandable = self.has_subfolders(tree, node_id);
        let disclosure = match (expandable, expanded) {
            (false, _) => "",
            (true, true) => "▾",
            (true, false) => "▸",
        };
        let theme = cx.theme();
        let (fg, muted, accent) = (theme.foreground, theme.muted_foreground, theme.list_active);
        let is_drive = node_id == tree.root() || node.parent == tree.root() || subst.is_some();
        let icon_color = if is_drive { muted } else { theme.primary };
        let is_folder = node_id != tree.root() && !is_drive;
        let drag = DragEntries::from_nodes(tree, vec![node_id]);
        let tooltip = subst.as_ref().map(|(_, _, target)| tr!("Points to {path}", path = target));
        let (icon, fallback) = match &subst {
            Some((_, root, _)) => (self.icons.as_ref().and_then(|i| IconCache::path_icon(i, root, cx)), IconName::HardDrive),
            None => (
                self.icons.as_ref().and_then(|i| IconCache::for_node(i, tree, node_id, expanded, cx)),
                model::icon_for(tree, node_id, expanded),
            ),
        };
        let name = match subst {
            Some((label, _, _)) => label,
            None => model::display_name(tree, node_id).to_string(),
        };

        self.row_base(ix, selected, cx)
            .pl(crate::zoom::scaled(6. + INDENT * depth as f32, cx))
            .when_some(tooltip, |this, tip| this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // A drag with the right button starts: it opens nothing.
                    if crate::right_drag::starting() {
                        return;
                    }
                    this.focus.focus(window, cx);
                    if event.click_count >= 2 {
                        this.toggle(node_id, via, cx);
                    } else {
                        this.activate_row(Row::Node { node: node_id, depth, via }, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, _, _| {
                    this.menu_target = Some(Row::Node { node: node_id, depth, via });
                }),
            )
            .when(is_folder, |this| {
                this.on_drag(drag, |entries, grabbed, _, cx| cx.new(|_| DragPreview::at_pointer(entries.label(), grabbed)))
                    .external_drag_payload(|entries: &DragEntries, _, _| entries.payload())
                    // Dragged with the right button: a menu asks at the drop.
                    .capture_any_mouse_down(crate::right_drag::press)
            })
            .when(node_id != tree.root(), |this| {
                this.drag_over::<DragEntries>(move |style, _, _, _| style.bg(accent))
                    .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(accent))
                    .on_drop(cx.listener(move |this, entries: &DragEntries, window, cx| {
                        let paths = entries.paths().iter().map(|(p, _)| p.clone()).collect();
                        this.dropped(node_id, paths, window, cx);
                    }))
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                        this.dropped(node_id, paths.paths().to_vec(), window, cx);
                    }))
                    // From a remote host: downloaded into the folder.
                    .drag_over::<DragRemote>(move |style, _, _, _| style.bg(accent))
                    .on_drop(cx.listener(move |this, drag: &DragRemote, _, cx| {
                        if let Some(folder) = this.tree.as_ref().map(|tree| tree.borrow().path(node_id)) {
                            drag.download_to(folder, cx);
                        }
                    }))
            })
            .child(
                div()
                    .id(("folder-disclosure", ix))
                    .w(px(10.))
                    .flex_shrink_0()
                    .text_color(muted)
                    .child(disclosure)
                    .when(!disclosure.is_empty(), |this| {
                        this.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                this.focus.focus(window, cx);
                                this.toggle(node_id, via, cx);
                                cx.stop_propagation();
                            }),
                        )
                    }),
            )
            .child(icons::icon_element(icon, fallback, icon_color))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(if node.repository {
                        model::repository_color(cx)
                    } else if node.compressed {
                        model::compressed_color(cx)
                    } else {
                        fg
                    })
                    .child(name),
            )
            .when(node.repository, |this| this.child(model::repository_mark(cx)))
            .child(self.value_column(tree, ix, node_id, cx))
            .into_any_element()
    }

    /// The column beside the name of folder `node_id` in row `ix`: what the
    /// folders are sorted by (see [`value_shown`](Self::value_shown)) –
    /// slanted while the folder is still being read; while searching,
    /// sizes and file counts are those of the matches, in the search's
    /// color. In the network only what is opened is read: nothing there.
    fn value_column(&self, tree: &TreeView, ix: usize, node_id: NodeId, cx: &App) -> Div {
        let value = if tree.network_depth(node_id).is_some() { String::new() } else { self.value_shown(tree, node_id) };
        let of_matches = self.matched.is_some() && matches!(self.sections.order.by, SortBy::Name | SortBy::Size | SortBy::OnDisk | SortBy::Files);
        let color = if of_matches { cx.theme().primary } else { cx.theme().muted_foreground };
        div()
            .debug_selector(move || format!("tree-value-{ix}"))
            .flex_shrink_0()
            .text_xs()
            .text_color(color)
            .when(!tree.node(node_id).is_complete(), |this| this.italic())
            .child(value)
    }

    fn dropped(&mut self, target: NodeId, paths: Vec<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handler) = self.on_drop.clone() {
            // Deferred: the handler updates other views and may update this one.
            window.defer(cx, move |window, cx| handler(DropTarget::Folder(target), paths, window, cx));
        }
    }

    /// The folder "New" creates in for the row right-clicked, and the handler.
    fn menu_folder(&self) -> Option<(NodeId, CommandHandler)> {
        let handler = self.on_command.clone()?;
        let node = match self.menu_target? {
            Row::Favorite(ix) => (*self.resolved.get(ix)?)?,
            Row::Visit(node) => node,
            Row::Node { node, .. } if node != 0 => node,
            _ => return None,
        };
        Some((node, handler))
    }

    fn context_menu(
        &self,
        menu: PopupMenu,
        new_item: Option<PopupMenuItem>,
        explorer: Vec<PopupMenuItem>,
        this: WeakEntity<Self>,
        options: crate::changes::Options,
    ) -> PopupMenu {
        let Some(handler) = self.on_command.clone() else { return menu };
        match self.menu_target {
            Some(Row::Favorite(ix)) => {
                let mut menu = menu;
                if let Some(Some(node)) = self.resolved.get(ix) {
                    menu = folder_menu(menu, *node, handler, false, new_item, explorer).separator();
                }
                menu.item(PopupMenuItem::new(tr!("Unpin from Quick access")).icon(Icon::new(IconName::PinOff)).on_click(move |_, _, cx| {
                    this.update(cx, |tree, cx| tree.unpin(ix, cx)).ok();
                }))
            }
            Some(Row::Host(ix)) => {
                let Some(name) = self.hosts.get(ix).map(|h| h.name.clone()) else { return menu };
                let (connect, edit, add, name2) = (this.clone(), this.clone(), this.clone(), name.clone());
                menu.item(PopupMenuItem::new(tr!("Connect")).icon(Icon::new(IconName::Server)).on_click(move |_, _, cx| {
                    connect.update(cx, |_, cx| cx.emit(FolderEvent::Host(name.clone()))).ok();
                }))
                .separator()
                .item(new_host_item(add))
                .item(PopupMenuItem::new(tr!("Edit hosts …")).icon(Icon::new(IconName::Settings)).on_click(move |_, _, cx| {
                    edit.update(cx, |_, cx| cx.emit(FolderEvent::ManageHosts(Some(name2.clone())))).ok();
                }))
            }
            Some(Row::Device(ix)) => {
                let Some(fingerprint) = self.device_list.get(ix).map(|d| d.info.fingerprint.clone()) else { return menu };
                let (send, search) = (this.clone(), this.clone());
                menu.item(PopupMenuItem::new(tr!("Send the selected files")).icon(Icon::new(IconName::Send)).on_click(move |_, _, cx| {
                    send.update(cx, |_, cx| cx.emit(FolderEvent::SendTo { device: fingerprint.clone(), paths: Vec::new() })).ok();
                }))
                .item(PopupMenuItem::new(tr!("Search again")).icon(Icon::new(IconName::RefreshCw)).on_click(move |_, _, cx| {
                    search.update(cx, |_, cx| cx.emit(FolderEvent::StartNearby)).ok();
                }))
            }
            Some(Row::AddHost) => menu.item(new_host_item(this.clone())).item(
                PopupMenuItem::new(tr!("Edit hosts …")).icon(Icon::new(IconName::Settings)).on_click(move |_, _, cx| {
                    this.update(cx, |_, cx| cx.emit(FolderEvent::ManageHosts(None))).ok();
                }),
            ),
            // "Recently changed": its options.
            Some(Row::Heading(Section::Changed)) => {
                let hide = this.clone();
                changes_menu(menu, this, self.changes_panel, options).separator().item(
                    PopupMenuItem::new(tr!("Hide – show again under View")).on_click(move |_, _, cx| {
                        hide.update(cx, |tree, cx| tree.set_shown(Section::Changed, false, cx)).ok();
                    }),
                )
            }
            Some(Row::Changed(place)) => {
                let Some(path) = self.changed.get(usize::from(place)).map(|recent| recent.path.clone()) else { return menu };
                let (show, exclude) = (this.clone(), this.clone());
                let menu = menu.item(PopupMenuItem::new(tr!("Show in its folder")).icon(Icon::new(IconName::FolderOpen)).on_click(move |_, _, cx| {
                    show.update(cx, |tree, cx| tree.show_changed(usize::from(place), cx)).ok();
                }));
                let exclude: crate::changes_panel::Excluder = Rc::new(move |path, folder, cx| {
                    exclude.update(cx, |_, cx| cx.emit(FolderEvent::Exclude { path, folder })).ok();
                });
                crate::changes_panel::exclude_items(menu.separator(), &path, exclude).separator().item(changes_panel_item(this, self.changes_panel))
            }
            Some(Row::Heading(section)) if section != Section::Favorites => {
                let folded = self.sections.folded.contains(&section);
                let (fold, hide, manage) = (this.clone(), this.clone(), this.clone());
                let menu = if section == Section::Remote {
                    menu.item(new_host_item(manage.clone()))
                        .item(PopupMenuItem::new(tr!("Edit hosts …")).icon(Icon::new(IconName::Settings)).on_click(move |_, _, cx| {
                            manage.update(cx, |_, cx| cx.emit(FolderEvent::ManageHosts(None))).ok();
                        }))
                        .separator()
                } else {
                    menu
                };
                menu.item(PopupMenuItem::new(if folded { tr!("Expand") } else { tr!("Collapse") }).on_click(move |_, _, cx| {
                    fold.update(cx, |tree, cx| tree.toggle_section(section, cx)).ok();
                }))
                .item(PopupMenuItem::new(tr!("Hide – show again under View")).on_click(move |_, _, cx| {
                    hide.update(cx, |tree, cx| tree.set_shown(section, false, cx)).ok();
                }))
            }
            Some(Row::Visit(node)) => folder_menu(menu, node, handler, true, new_item, explorer).separator().item(
                PopupMenuItem::new(tr!("Remove from list")).icon(Icon::new(IconName::X)).on_click(move |_, _, cx| {
                    this.update(cx, |tree, cx| tree.forget_visit(node, cx)).ok();
                }),
            ),
            // The network and its computers: open, or look again.
            Some(Row::Node { node, .. }) if self.tree.as_ref().is_some_and(|t| t.borrow().network_depth(node).is_some_and(|d| d <= 1)) => {
                let again = handler.clone();
                menu.item(PopupMenuItem::new(tr!("Open")).on_click(move |_, window, cx| handler(Command::Open, node, window, cx)))
                    .item(PopupMenuItem::new(tr!("Search again")).icon(Icon::new(IconName::RefreshCw)).on_click(move |_, window, cx| {
                        again(Command::Rescan, node, window, cx)
                    }))
            }
            // A subst drive: as a drive in "This PC" – nothing that would
            // hit the folder it stands for.
            Some(Row::Node { node, via, .. }) if self.subst_drive(node, via).is_some() => {
                let target = entry_menu::Target { node, is_dir: true, is_drive: true, can_pin: false, extract_to: None, decrypt: false };
                entry_menu::build(menu, target, handler, None, Vec::new())
            }
            Some(Row::Node { node, .. }) if node != 0 => {
                let is_drive = self.tree.as_ref().is_some_and(|t| t.borrow().node(node).parent == 0);
                folder_menu(menu, node, handler, !is_drive, new_item, explorer)
            }
            _ => menu,
        }
    }
}

/// "New host …" in the remote hosts' menus.
fn new_host_item(tree: WeakEntity<FolderTree>) -> PopupMenuItem {
    PopupMenuItem::new(tr!("New host …")).icon(Icon::new(IconName::Plus)).on_click(move |_, _, cx| {
        tree.update(cx, |_, cx| cx.emit(FolderEvent::NewHost)).ok();
    })
}

/// The folders from the root down to the deepest one that holds everything
/// in `visible` (hits and their ancestors): as long as a folder holds just
/// one visible entry and that is a folder, the common root is further down.
fn common_root_path(tree: &TreeView, visible: &HashSet<NodeId>) -> Vec<NodeId> {
    let mut path = vec![tree.root()];
    let mut node = tree.root();
    loop {
        let mut inside = tree.live_children(node).filter(|c| visible.contains(c));
        match (inside.next(), inside.next()) {
            (Some(only), None) if tree.node(only).is_dir() => {
                path.push(only);
                node = only;
            }
            _ => return path,
        }
    }
}

/// The entry at `path`: where it was `found` last time while it is still
/// there with that path, else looked for – which goes through each folder
/// on the way, a big one entry by entry – and noted (`lookups` counts).
fn locate(tree: &TreeView, found: &mut HashMap<std::path::PathBuf, NodeId>, lookups: &mut usize, path: &std::path::Path) -> Option<NodeId> {
    if let Some(&known) = found.get(path) {
        let node = tree.moved(known).unwrap_or(known);
        let there = tree.path(node);
        if !tree.node(node).removed
            && (there == path || (cfg!(any(windows, target_os = "macos")) && there.as_os_str().eq_ignore_ascii_case(path.as_os_str())))
        {
            if node != known {
                found.insert(path.to_path_buf(), node);
            }
            return Some(node);
        }
    }
    *lookups += 1;
    let node = tree.find_path(path);
    match node {
        Some(node) => found.insert(path.to_path_buf(), node),
        None => found.remove(path),
    };
    node
}

/// "This PC" or one of the drives (the scanned roots) right below it.
fn is_drive_or_root(tree: &TreeView, node: NodeId) -> bool {
    node == tree.root() || tree.node(node).parent == tree.root()
}

/// Subfolders of `id` in `order` (names break ties, A first), restricted
/// to `filter` if set; while searching (`matched`) sizes and file counts are
/// those of the matches. The drives keep their order.
fn subfolders(
    tree: &TreeView,
    id: NodeId,
    filter: Option<&HashSet<NodeId>>,
    matched: Option<&HashMap<NodeId, Matched>>,
    order: Order,
) -> Vec<NodeId> {
    let mut dirs: Vec<NodeId> = tree
        .live_children(id)
        .filter(|&c| tree.node(c).is_dir() && filter.is_none_or(|f| f.contains(&c)))
        .collect();
    if id == tree.root() {
        // The network has a section of its own.
        dirs.retain(|&c| Some(c) != tree.network());
        return dirs;
    }
    let found = |c: NodeId| matched.and_then(|m| m.get(&c)).copied().unwrap_or_default();
    let value = |c: NodeId| -> i128 {
        let node = tree.node(c);
        match order.by {
            SortBy::Name => 0,
            SortBy::Size if matched.is_some() => found(c).bytes.into(),
            SortBy::Size => node.size.into(),
            SortBy::OnDisk if matched.is_some() => found(c).allocated.into(),
            SortBy::OnDisk => node.allocated.into(),
            SortBy::Files if matched.is_some() => found(c).files.into(),
            SortBy::Files => node.files.into(),
            SortBy::Modified => node.newest.max(node.modified).into(),
            SortBy::Created => node.created.into(),
        }
    };
    dirs.sort_by_cached_key(|&c| {
        let value = value(c);
        (if order.descending { -value } else { value }, tree.name(c).to_lowercase())
    });
    if order.by == SortBy::Name && order.descending {
        dirs.reverse();
    }
    dirs
}

/// In the tree's tab row, beside the sort button: the value column's
/// filter – the folders below the drives by what the column shows (their
/// sizes in ranges, say). Highlighted while it narrows the tree.
fn value_filter_button(tree: Entity<FolderTree>, cx: &App) -> impl IntoElement {
    let (by, active) = {
        let tree = tree.read(cx);
        (tree.order().by, tree.values.is_some())
    };
    let primary = cx.theme().primary;
    div().debug_selector(|| "tree-value-filter".into()).child(
        Button::new("tree-value-filter")
            .xsmall()
            .ghost()
            .icon(Icon::new(IconName::Funnel).when(active, |icon| icon.text_color(primary)))
            .tooltip(tr!("Filter the folders by: {by}", by = by.label()))
            .on_click(move |event: &ClickEvent, window, cx| {
                tree.update(cx, |tree, cx| tree.open_value_filter(event.position(), window, cx));
            }),
    )
}

/// In the tree's tab row: what the folders are sorted by, as a menu.
fn sort_button(tree: Entity<FolderTree>, cx: &App) -> impl IntoElement {
    let order = tree.read(cx).order();
    Button::new("tree-sort")
        .xsmall()
        .ghost()
        .icon(Icon::new(IconName::ArrowDownUp))
        .tooltip(tr!("Sort folders by: {by}", by = order.by.label()))
        .dropdown_menu(move |menu, _, cx| {
            let order = tree.read(cx).order();
            let menu = SortBy::ALL.into_iter().fold(menu, |menu, by| {
                let tree = tree.clone();
                menu.item(PopupMenuItem::new(by.label()).checked(order.by == by).on_click(move |_, window, cx| {
                    tree.update(cx, |t, cx| t.set_order(Order { by, descending: by.descending_at_first() }, cx));
                    // The tab row belongs to the dock, which draws it anew.
                    window.refresh();
                }))
            });
            [(tr!("Ascending"), false), (tr!("Descending"), true)].into_iter().fold(menu.separator(), |menu, (label, down)| {
                let tree = tree.clone();
                menu.item(PopupMenuItem::new(label).checked(order.descending == down).on_click(move |_, window, cx| {
                    tree.update(cx, |t, cx| t.set_order(Order { descending: down, ..t.order() }, cx));
                    window.refresh();
                }))
            })
        })
}

impl Focusable for FolderTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FolderTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = uniform_list(
            "folder-tree",
            self.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| this.render_rows(range, cx)),
        )
        .track_scroll(&self.scroll)
        .size_full();

        let this = cx.entity().downgrade();
        div()
            .id("folder-tree-container")
            .key_context("FolderTree")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key_down(event, window, cx)))
            .size_full()
            .relative()
            .py_1()
            .text_sm()
            .child(list)
            .vertical_scrollbar(&self.scroll)
            // The value column's filter, over everything.
            .children(self.value_popup.as_ref().map(|popup| popup.render()))
            .context_menu(move |menu, window, cx| match this.upgrade() {
                Some(view) => tree_menu(view, menu, window, cx),
                None => menu,
            })
    }
}

/// The menu of the row right-clicked in `view`, built in the menu's own
/// context: if Explorer's entries are not read yet, it opens without them
/// and is built anew when they are.
fn tree_menu(view: Entity<FolderTree>, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let target = view.read(cx).menu_folder();
    let new_item = target.as_ref().map(|(folder, handler)| model::new_submenu(handler.clone(), *folder, window, cx));
    let path = target.and_then(|(folder, _)| view.read(cx).tree.as_ref().map(|t| t.borrow().path(folder)));
    let again = view.clone();
    let explorer = path
        .map(|path| explorer_menu::items(vec![path], window, cx, move |menu, window, cx| tree_menu(again, menu, window, cx)))
        .unwrap_or_default();
    let options = crate::changes::options(cx);
    view.read(cx).context_menu(menu, new_item, explorer, view.downgrade(), options)
}

/// The options of "Recently changed": in its menu (the gear) and when it
/// is right-clicked. `panel`: whether the Changes panel is open. (System
/// files never show here; only the panel may show them.)
fn changes_menu(menu: PopupMenu, tree: WeakEntity<FolderTree>, panel: bool, options: crate::changes::Options) -> PopupMenu {
    let own = tree.clone();
    menu.item(PopupMenuItem::new(tr!("Custom filter …")).checked(options.own).on_click(move |_, _, cx| {
        own.update(cx, |_, cx| cx.emit(FolderEvent::OwnFilter(!options.own))).ok();
    }))
    .item(PopupMenuItem::new(tr!("Show rate")).checked(options.rate).on_click(move |_, _, cx| {
        crate::changes::set_options(crate::changes::Options { rate: !options.rate, ..options }, cx);
    }))
    .item(changes_panel_item(tree, panel))
}

/// "Show panel": opens or closes the Changes panel.
fn changes_panel_item(tree: WeakEntity<FolderTree>, panel: bool) -> PopupMenuItem {
    PopupMenuItem::new(tr!("Show panel")).checked(panel).on_click(move |_, _, cx| {
        tree.update(cx, |_, cx| cx.emit(FolderEvent::ChangesPanel(!panel))).ok();
    })
}

/// The context menu for a folder (also used by the Files panel).
/// `new_item` ("New ▸") goes before the properties.
pub fn folder_menu(
    menu: PopupMenu,
    node: NodeId,
    handler: CommandHandler,
    can_pin: bool,
    new_item: Option<PopupMenuItem>,
    explorer: Vec<PopupMenuItem>,
) -> PopupMenu {
    let target = entry_menu::Target { node, is_dir: true, is_drive: false, can_pin, extract_to: None, decrypt: false };
    entry_menu::build(menu, target, handler, new_item, explorer)
}


#[cfg(test)]
mod tests {
    use super::common_root_path;
    use platzwart_core::search::with_ancestors;
    use std::fs;

    /// A search opens the tree only down to the folder the hits share.
    #[test]
    fn search_opens_down_to_the_common_root() {
        let root = std::env::temp_dir().join(format!("platzwart-common-root-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/b/c/deep")).unwrap();
        fs::create_dir_all(root.join("a/b/d")).unwrap();
        fs::write(root.join("a/b/c/deep/x.txt"), "x").unwrap();
        fs::write(root.join("a/b/d/y.txt"), "y").unwrap();
        fs::write(root.join("a/z.txt"), "z").unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let find = |path: &str| tree.find_path(&root.join(path)).unwrap();
        let name = |ids: &[platzwart_core::NodeId]| ids.iter().map(|&n| tree.name(n).to_string()).collect::<Vec<_>>();

        let two = with_ancestors(&tree.view(platzwart_core::ALL), &[find("a/b/c/deep/x.txt"), find("a/b/d/y.txt")]);
        let path = common_root_path(&tree.view(platzwart_core::ALL), &two);
        assert_eq!(name(&path[2..]), ["a", "b"], "c and d stay folded");

        // A hit directly in a folder stops there.
        let near = with_ancestors(&tree.view(platzwart_core::ALL), &[find("a/z.txt"), find("a/b/d/y.txt")]);
        assert_eq!(name(&common_root_path(&tree.view(platzwart_core::ALL), &near)[2..]), ["a"]);

        // A single hit: down to its folder.
        let one = with_ancestors(&tree.view(platzwart_core::ALL), &[find("a/b/c/deep/x.txt")]);
        assert_eq!(name(&common_root_path(&tree.view(platzwart_core::ALL), &one)[2..]), ["a", "b", "c", "deep"]);
        fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod place_tests {
    use super::{FolderEvent, FolderTree, Row, Section};
    use gpui_kit::TestAppContext;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Remote hosts and LocalSend are listed before any scan, a row below
    /// the hosts sets up a new one (drawn in a window never shown).
    #[gpui_kit::test]
    fn places_show_without_a_scan(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            tree.refresh(cx);
            tree
        });
        cx.run_until_parked();
        let asked = Rc::new(Cell::new(false));
        let flag = asked.clone();
        cx.update(|_, cx| {
            cx.subscribe(&tree, move |_, event: &FolderEvent, _| {
                if matches!(event, FolderEvent::NewHost) {
                    flag.set(true);
                }
            })
            .detach();
        });
        tree.update(cx, |t, cx| {
            let remote = t.rows.iter().position(|r| *r == Row::Heading(Section::Remote)).expect("remote hosts listed");
            assert_eq!(t.rows.get(remote + 1), Some(&Row::AddHost));
            assert!(t.rows.contains(&Row::Heading(Section::Nearby)));
            t.activate_row(Row::AddHost, cx);
        });
        cx.run_until_parked();
        assert!(asked.get(), "a click on “Add a host” sets up a new one");

        // Pinned and unpinned before a scan, when nothing is looked for
        // yet (nothing is saved).
        tree.update(cx, |t, cx| {
            t.pin(&std::env::temp_dir(), cx);
            t.unpin(0, cx);
            assert!(t.favorites.is_empty());
        });

        // Scanned: they follow "This PC" and its folders, as the network
        // does in Explorer.
        let root = std::env::temp_dir().join(format!("platzwart-places-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        tree.update(cx, |t, cx| {
            t.set_tree(crate::model::SharedTree::new(scanned, platzwart_core::ALL), cx);
            let last_folder = t.rows.iter().rposition(|r| matches!(r, Row::Node { .. })).expect("folders listed");
            let remote = t.rows.iter().position(|r| *r == Row::Heading(Section::Remote)).unwrap();
            let nearby = t.rows.iter().position(|r| *r == Row::Heading(Section::Nearby)).unwrap();
            assert!(last_folder < remote && remote < nearby, "{:?}", t.rows);
        });
    }

    /// Lines set the groups apart, as in Explorer: Quick access, "This PC"
    /// with the network, the remote hosts with LocalSend – each line a row
    /// of its own, drawn across the panel, never first, last or twice. The
    /// arrow keys pass over them (drawn in a window never shown; the
    /// favorite is only in the tree, nothing is saved).
    #[gpui_kit::test]
    fn lines_between_the_groups(cx: &mut TestAppContext) {
        use gpui_kit::{Focusable as _, px};
        use platzwart_core::network::NETWORK;
        use std::path::Path;
        cx.update(gpui_kit::init);
        let drive = std::env::temp_dir();
        let whole = platzwart_core::FsTree::with_on_demand([(drive.as_path(), "Laufwerk")], [(Path::new(NETWORK), "Network", true)]);
        let shared = crate::model::SharedTree::new(whole, platzwart_core::ALL);
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            tree.favorites.push(crate::favorites::Favorite { label: "Temp".into(), path: drive.clone() });
            tree.set_tree(shared.clone(), cx);
            tree
        });
        let (separators, this_pc) = tree.read_with(cx, |t, _| {
            let rows = &t.rows;
            let position = |row: Row| rows.iter().position(|r| *r == row).unwrap();
            let separators: Vec<usize> = (0..rows.len()).filter(|&ix| rows[ix] == Row::Separator).collect();
            let this_pc = rows.iter().position(|r| matches!(r, Row::Node { depth: 0, .. })).unwrap();
            assert_eq!(rows[1], Row::Favorite(0), "{rows:?}");
            // Nothing visited, nothing changed: the heading of the recent
            // folders stands anyway, for "Recently changed" beside it.
            let recent = position(Row::Heading(Section::Recent));
            assert_eq!(separators, [recent - 1, this_pc - 1, position(Row::Heading(Section::Remote)) - 1], "{rows:?}");
            assert_ne!(rows[position(Row::Heading(Section::Network)) - 1], Row::Separator, "the network belongs to “This PC”");
            (separators, this_pc)
        });

        cx.run_until_parked();
        let width = cx.update(|window, _| window.viewport_size().width);
        for ix in separators {
            let row = cx.debug_bounds(format!("folder-separator-{ix}").leak()).expect("the separator's row is drawn");
            let line = cx.debug_bounds(format!("folder-separator-line-{ix}").leak()).expect("its line is drawn");
            assert_eq!(line.size.height, px(1.));
            assert!(line.size.width > width / 2., "across the panel: {line:?} of {width:?}");
            assert!(line.top() > row.top() && line.bottom() < row.bottom(), "inside its row: {line:?} in {row:?}");
        }

        cx.update(|window, cx| window.focus(&tree.read(cx).focus_handle(cx), cx));
        tree.update(cx, |t, cx| t.activate_row(Row::Node { node: shared.borrow().root(), depth: 0, via: None }, cx));
        cx.simulate_keystrokes("up");
        assert_eq!(tree.read_with(cx, |t, _| t.selected_row()), Some(1), "↑ from “This PC” to the favorite, past the line");
        cx.simulate_keystrokes("down");
        assert_eq!(tree.read_with(cx, |t, _| t.selected_row()), Some(this_pc), "↓ back");
    }

    /// The network has a section of its own below "This PC" (not among its
    /// drives): its computers, and a row that looks for them – a click
    /// opens the network. Unfolding a computer asks for its shares (here
    /// nothing is asked: the tree is only told what was found).
    #[gpui_kit::test]
    fn the_network_below_this_pc(cx: &mut TestAppContext) {
        use platzwart_core::network::NETWORK;
        use std::path::Path;
        cx.update(gpui_kit::init);
        let drive = std::env::temp_dir();
        let whole = platzwart_core::FsTree::with_on_demand([(drive.as_path(), "Laufwerk")], [(Path::new(NETWORK), "Network", true)]);
        let network = whole.network().expect("the network is in the tree");
        let shared = crate::model::SharedTree::new(whole, platzwart_core::ALL);
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            tree.set_tree(shared.clone(), cx);
            tree
        });
        let nodes = |t: &FolderTree| t.rows.iter().filter_map(|r| if let Row::Node { node, depth, .. } = r { Some((*node, *depth)) } else { None }).collect::<Vec<_>>();
        let position = |t: &FolderTree, row: Row| t.rows.iter().position(|r| *r == row);
        tree.update(cx, |t, _| {
            let heading = position(t, Row::Heading(Section::Network)).expect("a section for the network");
            assert_eq!(t.rows.get(heading + 1), Some(&Row::FindComputers), "no computers yet: look for them");
            assert!(heading < position(t, Row::Heading(Section::Remote)).unwrap());
            assert!(nodes(t).iter().all(|&(n, _)| n != network), "not a drive of “This PC”: {:?}", t.rows);
        });

        let selected = Rc::new(std::cell::RefCell::new(Vec::new()));
        let record = selected.clone();
        cx.update(|_, cx| {
            cx.subscribe(&tree, move |_, event: &FolderEvent, _| match event {
                FolderEvent::Selected(node) => record.borrow_mut().push(("Selected", *node)),
                FolderEvent::Unfolded(node) => record.borrow_mut().push(("Unfolded", *node)),
                _ => {}
            })
            .detach();
        });
        tree.update(cx, |t, cx| t.activate_row(Row::FindComputers, cx));
        cx.run_until_parked();
        assert_eq!(selected.borrow().last().map(|s| s.1), Some(network), "the row opens the network");

        // Computers found: they follow the heading, at the left edge; one
        // unfolded asks for its shares.
        let nas = shared.borrow_mut().add_on_demand(network, &["NAS".into(), "PC".into()])[0];
        tree.update(cx, |t, cx| {
            t.refresh(cx);
            let heading = position(t, Row::Heading(Section::Network)).unwrap();
            assert_eq!(t.rows.get(heading + 1), Some(&Row::Node { node: nas, depth: 0, via: None }));
            t.toggle(nas, None, cx);
        });
        cx.run_until_parked();
        assert!(selected.borrow().iter().any(|(event, node)| *event == "Unfolded" && *node == nas), "{:?}", selected.borrow());
    }

    /// Ctrl+C, X and V, Del, Shift+Del and F2 in the tree go to the folder
    /// selected, as in the Files panel; on "This PC" they do nothing. Other
    /// keys with Ctrl still move (only recorded: nothing copied or deleted).
    #[gpui_kit::test]
    fn keys_for_the_folder(cx: &mut TestAppContext) {
        use crate::model::Command;
        use gpui_kit::Focusable as _;
        use platzwart_core::NodeId;
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ordner")).unwrap();
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let folder = scanned.find_path(&root.join("ordner")).unwrap();
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);
        let ran: Rc<std::cell::RefCell<Vec<(Command, NodeId)>>> = Rc::default();
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            tree.set_tree(shared.clone(), cx);
            let record = ran.clone();
            tree.set_handlers(Rc::new(move |command, node, _, _| record.borrow_mut().push((command, node))), Rc::new(|_, _, _, _| {}));
            tree
        });
        cx.update(|window, cx| window.focus(&tree.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("ctrl-c delete f2");
        cx.run_until_parked();
        assert!(ran.borrow().is_empty(), "“This PC” is selected: nothing");
        let before = tree.read_with(cx, |t, _| t.selected_row());
        cx.simulate_keystrokes("ctrl-down");
        assert_ne!(tree.read_with(cx, |t, _| t.selected_row()), before, "Ctrl+↓ still moves");

        tree.update(cx, |t, cx| t.reveal(folder, cx));
        cx.simulate_keystrokes("ctrl-c ctrl-x ctrl-v delete shift-delete f2");
        cx.run_until_parked();
        let expected = [Command::Copy, Command::Cut, Command::Paste, Command::Trash, Command::Delete, Command::Rename].map(|c| (c, folder));
        assert_eq!(*ran.borrow(), expected);
    }

    /// Letters jump to the first folder shown that starts with them, the
    /// same letter again to the next; typed quickly, one word (only
    /// recorded: nothing opened).
    #[gpui_kit::test]
    fn letters_jump_to_the_folder(cx: &mut TestAppContext) {
        use super::Selection;
        use gpui_kit::Focusable as _;
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-letters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["alpha", "beta", "bravo", "Gamma", "beta/unten"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let top = scanned.node(scanned.root()).first_child;
        let [alpha, beta, bravo, gamma] = ["alpha", "beta", "bravo", "Gamma"].map(|n| scanned.find_path(&root.join(n)).unwrap());
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);
        let opened: Rc<std::cell::RefCell<Vec<platzwart_core::NodeId>>> = Rc::default();
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            tree.set_tree(shared.clone(), cx);
            tree.expanded.insert(top);
            tree.refresh(cx);
            tree.reveal(top, cx);
            tree
        });
        let record = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&tree, move |_, event: &FolderEvent, _| {
                if let FolderEvent::Selected(node) = event {
                    record.borrow_mut().push(*node);
                }
            })
            .detach();
        });
        cx.update(|window, cx| window.focus(&tree.read(cx).focus_handle(cx), cx));
        let selected = |cx: &mut gpui_kit::VisualTestContext| tree.read_with(cx, |t, _| t.selected);
        let pause = |cx: &mut gpui_kit::VisualTestContext| tree.update(cx, |t, _| t.typing.clear());

        cx.simulate_keystrokes("g");
        assert_eq!(selected(cx), Some(Selection::Node(gamma)), "big or small alike");
        pause(cx);
        cx.simulate_keystrokes("b");
        assert_eq!(selected(cx), Some(Selection::Node(beta)));
        cx.simulate_keystrokes("r");
        assert_eq!(selected(cx), Some(Selection::Node(bravo)), "“br”: one word");
        pause(cx);
        cx.simulate_keystrokes("b");
        assert_eq!(selected(cx), Some(Selection::Node(beta)), "B again from bravo: round to beta");
        pause(cx);
        cx.simulate_keystrokes("u");
        assert_eq!(selected(cx), Some(Selection::Node(beta)), "“unten” is folded away: it stays");
        pause(cx);
        cx.simulate_keystrokes("a");
        assert_eq!(selected(cx), Some(Selection::Node(alpha)));
        cx.run_until_parked();
        assert_eq!(*opened.borrow(), [gamma, beta, bravo, beta, alpha], "each shown in the list");
    }

    /// Drives are not counted as visits, nor shown if they were before;
    /// their folders are.
    #[gpui_kit::test]
    fn drives_are_no_visits(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-visits-drives-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("projekte")).unwrap();
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let drive = scanned.node(scanned.root()).first_child;
        let folder = scanned.find_path(&root.join("projekte")).unwrap();
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);
        let (tree, cx) = cx.add_window_view(|_, cx| FolderTree::new(cx));
        let visits = |t: &FolderTree| t.rows.iter().filter_map(|r| if let Row::Visit(n) = r { Some(*n) } else { None }).collect::<Vec<_>>();
        tree.update(cx, |t, cx| {
            t.set_tree(shared.clone(), cx);
            for _ in 0..3 {
                t.record_visit(drive, cx);
                t.record_visit(folder, cx);
            }
            assert_eq!(visits(t), [folder], "the drive is no visit");
            // Visited three times, it is listed once, as recent – there is
            // no section of the most visited.
            let at = t.rows.iter().position(|r| *r == Row::Visit(folder)).unwrap();
            assert_eq!(t.rows[at - 1], Row::Heading(Section::Recent), "{:?}", t.rows);
            // One remembered from before: not shown.
            t.visits.record(&root, crate::visits::now());
            t.visits.record(&root, crate::visits::now());
            t.refresh(cx);
            assert_eq!(visits(t), [folder]);
        });
    }

    /// Searching for a group (`@code`): only folders with code files show,
    /// each with the size of its code files, and a folder whose subfolders
    /// hold none has nothing to open (drawn in a window never shown).
    /// The folders by name (A first, case aside), by size, by files – each
    /// either way; while searching by what the matches hold. The choice is
    /// remembered (here: written and read back as text).
    #[gpui_kit::test]
    fn sorting_the_folders(cx: &mut TestAppContext) {
        use super::{Order, Sections, SortBy};
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, size) in [("alpha/a.bin", 9000), ("beta/1.txt", 10), ("beta/2.txt", 10), ("beta/3.rs", 10), ("Gamma/x.bin", 500), ("Gamma/y.bin", 500)] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![b'x'; size]).unwrap();
        }
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let top = scanned.node(scanned.root()).first_child;
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);
        let names = |t: &FolderTree| -> Vec<String> {
            let data = shared.borrow();
            t.rows.iter().filter_map(|r| if let Row::Node { node, depth: 2, .. } = r { Some(data.name(*node).to_string()) } else { None }).collect()
        };

        let (tree, cx) = cx.add_window_view(|_, cx| FolderTree::new(cx));
        assert!(crate::panels::bar(gpui_kit::component::dock::PanelId::from(tree.entity_id())).is_some(), "a sort button in the tab row");
        tree.update(cx, |t, cx| {
            t.set_tree(shared.clone(), cx);
            t.expanded.insert(top);
            t.refresh(cx);
            assert_eq!(names(t), ["alpha", "beta", "Gamma"], "by name, A first");
            let by = |by: SortBy, descending: bool| Order { by, descending };
            t.set_order(by(SortBy::Name, true), cx);
            assert_eq!(names(t), ["Gamma", "beta", "alpha"]);
            t.set_order(by(SortBy::Size, true), cx);
            assert_eq!(names(t), ["alpha", "Gamma", "beta"], "the largest first");
            t.set_order(by(SortBy::Size, false), cx);
            assert_eq!(names(t), ["beta", "Gamma", "alpha"]);
            t.set_order(by(SortBy::Files, true), cx);
            assert_eq!(names(t), ["beta", "Gamma", "alpha"], "the most files first");
            // What they take on the drive: depends on the file system.
            t.set_order(by(SortBy::OnDisk, true), cx);
            let mut on_disk: Vec<(u64, String)> = {
                let data = shared.borrow();
                data.live_children(top).map(|c| (data.node(c).allocated, data.name(c).to_string())).collect()
            };
            on_disk.sort_by_key(|(allocated, name)| (std::cmp::Reverse(*allocated), name.to_lowercase()));
            assert_eq!(names(t), on_disk.into_iter().map(|(_, name)| name).collect::<Vec<_>>(), "what takes the most first");

            // Searching for code: only beta holds some – by size of the matches,
            // beta's one file comes before the folders without any.
            use platzwart_core::search::{self, Exclusions, Query, SearchOptions, type_group};
            let data = shared.borrow();
            let options = SearchOptions { extensions: type_group("code").unwrap().iter().map(|e| e.to_string()).collect(), ..Default::default() };
            let query = Query::new(&options).unwrap().unwrap();
            let hits = search::find_by_name(&data, top, &query, &Exclusions::default(), usize::MAX);
            let matched = std::sync::Arc::new(search::matched_below(&data, &hits));
            drop(data);
            t.set_filter(None, Some(matched), cx);
            t.set_order(by(SortBy::Size, true), cx);
            assert_eq!(names(t), ["beta", "alpha", "Gamma"], "by what the matches hold, ties by name");
        });

        let kept = Sections { order: Order { by: SortBy::Modified, descending: true }, ..Default::default() };
        assert_eq!(Sections::parse(&kept.text()).order, kept.order, "remembered");
        assert_eq!(Sections::parse("").order, Order::default(), "at first by name");
    }

    #[gpui_kit::test]
    fn search_shows_the_matches_sizes(cx: &mut TestAppContext) {
        use platzwart_core::search::{self, Exclusions, Query, SearchOptions, type_group};
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-matched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("app/src")).unwrap();
        std::fs::create_dir_all(root.join("app/docs")).unwrap();
        std::fs::create_dir_all(root.join("fotos")).unwrap();
        for (file, size) in [("app/main.rs", 30), ("app/src/lib.rs", 100), ("app/docs/handbuch.pdf", 5000), ("fotos/bild.jpg", 9000)] {
            std::fs::write(root.join(file), vec![b'x'; size]).unwrap();
        }
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let at = |path: &str| scanned.find_path(&root.join(path)).unwrap();
        let (app, src, docs, fotos) = (at("app"), at("app/src"), at("app/docs"), at("fotos"));
        let top = scanned.node(scanned.root()).first_child;
        let options = SearchOptions { extensions: type_group("code").unwrap().iter().map(|e| e.to_string()).collect(), ..Default::default() };
        let query = Query::new(&options).unwrap().unwrap();
        let hits = search::find_by_name(&scanned.view(platzwart_core::ALL), top, &query, &Exclusions::default(), usize::MAX);
        let visible = std::sync::Arc::new(search::with_ancestors(&scanned.view(platzwart_core::ALL), &hits));
        let matched = std::sync::Arc::new(search::matched_below(&scanned.view(platzwart_core::ALL), &hits));
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);

        let (tree, cx) = cx.add_window_view(|_, cx| FolderTree::new(cx));
        tree.update(cx, |t, cx| {
            t.set_tree(shared.clone(), cx);
            let whole = t.size_shown(&shared.borrow(), app);
            assert!(whole > 5000, "without a search: the whole size");
            t.set_filter(Some(visible), Some(matched), cx);
            let data = shared.borrow();
            assert_eq!(t.size_shown(&data, app), 130, "only the code files");
            assert_eq!(t.size_shown(&data, src), 100);
            assert_eq!(t.size_shown(&data, top), 130);
            let shown: Vec<_> = t.rows.iter().filter_map(|r| if let Row::Node { node, .. } = r { Some(*node) } else { None }).collect();
            assert!(shown.contains(&app) && !shown.contains(&fotos) && !shown.contains(&docs), "{shown:?}");
            assert!(t.has_subfolders(&data, app) && !t.has_subfolders(&data, src));
            drop(data);
            t.set_filter(None, None, cx);
            assert_eq!(t.size_shown(&shared.borrow(), app), whole);
        });
    }

    /// Beside each folder: what the folders are sorted by – by name, the
    /// size; by files, how many (while searching: of the matches); by a
    /// date, the day. Beside a Quick access entry too, once its folder is
    /// scanned. Drawn, the value keeps clear of the scrollbar.
    #[gpui_kit::test]
    fn the_column_shows_what_is_sorted_by(cx: &mut TestAppContext) {
        use super::{Order, SortBy};
        use crate::model::format_day;
        use gpui_kit::base::Scrollbar;
        use platzwart_core::format;
        use platzwart_core::search::{self, Exclusions, Query, SearchOptions, type_group};
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-column-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, size) in [("alpha/a.bin", 9000), ("alpha/b.rs", 10), ("alpha/c.rs", 10), ("beta/1.txt", 10)] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![b'x'; size]).unwrap();
        }
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let alpha = scanned.find_path(&root.join("alpha")).unwrap();
        let node = scanned.node(alpha);
        let top = scanned.node(scanned.root()).first_child;
        let options = SearchOptions { extensions: type_group("code").unwrap().iter().map(|e| e.to_string()).collect(), ..Default::default() };
        let hits = search::find_by_name(&scanned.view(platzwart_core::ALL), top, &Query::new(&options).unwrap().unwrap(), &Exclusions::default(), usize::MAX);
        let matched = std::sync::Arc::new(search::matched_below(&scanned.view(platzwart_core::ALL), &hits));
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);

        let (tree, cx) = cx.add_window_view(|_, cx| FolderTree::new(cx));
        let by = |by: SortBy| Order { by, descending: by.descending_at_first() };
        let values = tree.update(cx, |t, cx| {
            // Quick access: "alpha", and a folder not there (nothing is saved).
            t.favorites.push(crate::favorites::for_path(&root.join("alpha")));
            t.favorites.push(crate::favorites::for_path(&root.join("nirgends")));
            t.set_tree(shared.clone(), cx);
            let mut values = Vec::new();
            for order in SortBy::ALL {
                t.set_order(by(order), cx);
                values.push(t.value_shown(&shared.borrow(), alpha));
            }
            t.set_filter(None, Some(matched), cx);
            t.set_order(by(SortBy::Files), cx);
            values.push(t.value_shown(&shared.borrow(), alpha));
            t.set_filter(None, None, cx);
            t.set_order(by(SortBy::Name), cx);
            values
        });
        let (size, on_disk) = (format::bytes(node.size), format::bytes(node.allocated));
        let (modified, created) = (format_day(node.newest.max(node.modified)), format_day(node.created));
        assert_eq!(values, [size.clone(), size, on_disk, trn!(3, "{n} file", "{n} files"), modified.clone(), created, trn!(2, "{n} file", "{n} files")]);
        assert!(!modified.is_empty() && !modified.contains(':'), "the day, no time: {modified}");

        cx.run_until_parked();
        let width = cx.update(|window, _| window.viewport_size().width);
        let rows = tree.read_with(cx, |t, _| t.rows.len());
        assert_eq!(tree.read_with(cx, |t, _| t.rows[1..3].to_vec()), [Row::Favorite(0), Row::Favorite(1)]);
        assert!(cx.debug_bounds("tree-value-1").is_some(), "beside the entry for “alpha”");
        assert!(cx.debug_bounds("tree-value-2").is_none(), "none beside the one not there");
        let drawn: Vec<_> = (0..rows).filter_map(|ix| cx.debug_bounds(format!("tree-value-{ix}").leak())).collect();
        assert!(!drawn.is_empty(), "values drawn");
        for bounds in drawn {
            assert!(bounds.right() <= width - Scrollbar::width(), "{bounds:?} reaches under the scrollbar ({width:?})");
        }
    }

    /// A subst drive stands among the drives of "This PC", by its letter,
    /// with the folders of the folder it stands for: unfolded and selected
    /// there apart from that folder's own place, and what is opened inside
    /// it stays below it. Left goes up to "This PC"; on the drive itself
    /// only pasting goes to that folder (only recorded: nothing pasted).
    #[gpui_kit::test]
    fn subst_drives_among_the_drives(cx: &mut TestAppContext) {
        use super::{Anchor, Selection};
        use crate::model::Command;
        use gpui_kit::Focusable as _;
        use platzwart_core::NodeId;
        use platzwart_core::browse::{DriveInfo, DriveKind};
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-subst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("projekte/a/b")).unwrap();
        std::fs::create_dir_all(root.join("anderes")).unwrap();
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let this_pc = scanned.root();
        let drive = scanned.node(this_pc).first_child;
        let [projekte, a, b, anderes] = ["projekte", "projekte/a", "projekte/a/b", "anderes"].map(|p| scanned.find_path(&root.join(p)).unwrap());
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);
        let subst = DriveInfo {
            root: "S:\\".into(),
            label: "(S:) Projekte".into(),
            kind: DriveKind::Fixed,
            total: None,
            free: None,
            subst_of: Some(root.join("projekte")),
            same_volume_as: None,
        };
        let ran: Rc<std::cell::RefCell<Vec<(Command, NodeId)>>> = Rc::default();
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            tree.set_tree(shared.clone(), cx);
            tree.set_drives(&[subst], cx);
            let record = ran.clone();
            tree.set_handlers(Rc::new(move |command, node, _, _| record.borrow_mut().push((command, node))), Rc::new(|_, _, _, _| {}));
            tree
        });
        let events: Rc<std::cell::RefCell<Vec<(&str, NodeId)>>> = Rc::default();
        let record = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&tree, move |_, event: &FolderEvent, _| match event {
                FolderEvent::Selected(node) => record.borrow_mut().push(("Selected", *node)),
                FolderEvent::Shortcut(node) => record.borrow_mut().push(("Shortcut", *node)),
                _ => {}
            })
            .detach();
        });
        let nodes = |t: &FolderTree| {
            t.rows.iter().filter_map(|r| if let Row::Node { node, depth, via } = *r { Some((node, depth, via)) } else { None }).collect::<Vec<_>>()
        };
        let selected = |cx: &mut gpui_kit::VisualTestContext| tree.read_with(cx, |t, _| t.selected);
        let s = Some(Anchor::Subst(0));
        tree.update(cx, |t, _| {
            assert_eq!(nodes(t), [(this_pc, 0, None), (drive, 1, None), (projekte, 1, s)], "after the drive before it by letter");
            let row = t.node_row_at(projekte, s).unwrap();
            assert_eq!(t.row_named("(s:)"), Some(row), "by its label");
        });

        // Opened like a drive in "This PC": no visit.
        let row = tree.read_with(cx, |t, _| t.node_row_at(projekte, s).unwrap());
        tree.update(cx, |t, cx| t.activate_row(t.rows[row], cx));
        cx.run_until_parked();
        assert_eq!(*events.borrow(), [("Shortcut", projekte)]);
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Subst(0), node: projekte }));

        // On the drive itself: only pasting, into the folder it stands for.
        cx.update(|window, cx| window.focus(&tree.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("ctrl-c ctrl-x delete shift-delete f2 ctrl-v");
        cx.run_until_parked();
        assert_eq!(*ran.borrow(), [(Command::Paste, projekte)]);

        // → unfolds it, there only; → again to its first folder.
        cx.simulate_keystrokes("right");
        tree.update(cx, |t, _| {
            assert!(nodes(t).contains(&(a, 2, s)), "{:?}", t.rows);
            assert!(!nodes(t).iter().any(|&(n, _, via)| n == a && via.is_none()), "not in its own place");
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Subst(0), node: a }));
        assert_eq!(events.borrow().last(), Some(&("Selected", a)), "a folder below it is opened as any");

        // Opened inside it (from the list): it stays below the drive.
        tree.update(cx, |t, cx| t.reveal(b, cx));
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Subst(0), node: b }));
        tree.update(cx, |t, _| {
            assert!(nodes(t).contains(&(b, 3, s)), "{:?}", t.rows);
            assert!(!t.expanded.contains(&drive), "its own place stays folded");
        });

        // ← up to the drive and on to "This PC", folding on the way.
        cx.simulate_keystrokes("left");
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Subst(0), node: a }));
        cx.simulate_keystrokes("left left");
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Subst(0), node: projekte }));
        cx.simulate_keystrokes("left left");
        assert_eq!(selected(cx), Some(Selection::Node(this_pc)));

        // Elsewhere: in its own place.
        tree.update(cx, |t, cx| t.activate_row(t.rows[row], cx));
        tree.update(cx, |t, cx| t.reveal(anderes, cx));
        assert_eq!(selected(cx), Some(Selection::Node(anderes)));
        assert!(tree.read_with(cx, |t, _| t.expanded.contains(&drive)));
    }

    /// Quick access entries unfold like folders: their folders show below
    /// them, apart from their own place (which stays folded); ▸ only beside
    /// an entry with folders – without, a click there opens it and unfolds
    /// nothing. Many unfolded, the rows are made on a thread, the entries
    /// with them. → goes in, ← up to the entry and no further. What is
    /// opened inside an entry is shown there – inside the entry one went in
    /// by, though it lies in another too –, what lies outside in its own
    /// place, and so is what a place no longer pinned names. Unpinned,
    /// what was unfolded below an entry goes, the entries after it keep
    /// theirs, and a folder selected in it is selected in its own place
    /// (drawn in a window never shown; nothing is saved).
    #[gpui_kit::test]
    fn quick_access_unfolds_as_a_tree(cx: &mut TestAppContext) {
        use super::{Anchor, Place, Selection};
        use gpui_kit::{Focusable as _, Modifiers};
        use platzwart_core::NodeId;
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-quick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["projekte/a/b", "projekte/c", "anderes"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let (this_pc, drive) = (scanned.root(), scanned.node(scanned.root()).first_child);
        let [projekte, a, b, c, anderes] =
            ["projekte", "projekte/a", "projekte/a/b", "projekte/c", "anderes"].map(|p| scanned.find_path(&root.join(p)).unwrap());
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            for folder in ["projekte", "projekte/a", "projekte/c"] {
                tree.favorites.push(crate::favorites::for_path(&root.join(folder)));
            }
            tree.set_tree(shared.clone(), cx);
            tree
        });
        let events: Rc<std::cell::RefCell<Vec<(&str, NodeId)>>> = Rc::default();
        let record = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&tree, move |_, event: &FolderEvent, _| match event {
                FolderEvent::Selected(node) => record.borrow_mut().push(("Selected", *node)),
                FolderEvent::Unfolded(node) => record.borrow_mut().push(("Unfolded", *node)),
                _ => {}
            })
            .detach();
        });
        let nodes = |t: &FolderTree| {
            t.rows.iter().filter_map(|r| if let Row::Node { node, depth, via } = *r { Some((node, depth, via)) } else { None }).collect::<Vec<_>>()
        };
        let below_entries = |t: &FolderTree| nodes(t).into_iter().filter(|&(_, _, via)| matches!(via, Some(Anchor::Favorite(_)))).collect::<Vec<_>>();
        let selected = |cx: &mut gpui_kit::VisualTestContext| tree.read_with(cx, |t, _| t.selected);
        let (q0, q1) = (Some(Anchor::Favorite(0)), Some(Anchor::Favorite(1)));
        tree.read_with(cx, |t, _| {
            assert_eq!(t.rows[1..4], [Row::Favorite(0), Row::Favorite(1), Row::Favorite(2)], "folded at first");
            assert!(below_entries(t).is_empty());
        });

        // Many folders unfolded: on a thread, the entries with them (here: from one on).
        tree.update(cx, |t, cx| {
            t.make_on_threads_from(1);
            t.toggle(projekte, q0, cx);
            assert!(t.thread_making().0, "on a thread");
        });
        cx.run_until_parked();
        tree.update(cx, |t, cx| {
            assert_eq!(below_entries(t), [(a, 2, q0), (c, 2, q0)]);
            t.make_on_threads_from(super::THREAD_FROM);
            t.toggle(projekte, q0, cx);
            assert!(below_entries(t).is_empty(), "folded again");
        });

        // ▸ beside "projekte": clicked, its folders show below it – its own
        // place stays folded, nothing is opened.
        events.borrow_mut().clear();
        cx.run_until_parked();
        let disclosure = cx.debug_bounds("favorite-disclosure-0").expect("drawn");
        cx.simulate_click(disclosure.center(), Modifiers::none());
        cx.run_until_parked();
        tree.read_with(cx, |t, _| {
            assert_eq!(t.rows[1..4], [Row::Favorite(0), Row::Node { node: a, depth: 2, via: q0 }, Row::Node { node: c, depth: 2, via: q0 }]);
            assert!(t.node_row(a).is_none() && !t.expanded.contains(&drive), "its own place stays folded");
        });
        assert_eq!(*events.borrow(), [("Unfolded", projekte)]);
        assert_eq!(selected(cx), Some(Selection::Node(this_pc)), "nothing opened");

        // "c" has no folders: no ▸, a click there opens it and unfolds nothing.
        let disclosure = cx.debug_bounds("favorite-disclosure-2").expect("drawn");
        cx.simulate_click(disclosure.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(selected(cx), Some(Selection::Favorite(2)));
        assert_eq!(events.borrow().last(), Some(&("Selected", c)));
        tree.read_with(cx, |t, _| assert_eq!(below_entries(t), [(a, 2, q0), (c, 2, q0)], "nothing below “c”"));

        // From the entry → to its first folder, which is opened there.
        tree.update(cx, |t, cx| t.activate_row(Row::Favorite(0), cx));
        cx.update(|window, cx| window.focus(&tree.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Favorite(0), node: a }));
        assert_eq!(events.borrow().last(), Some(&("Selected", a)));
        assert_eq!(tree.read_with(cx, |t, _| t.place()), Place::Favorite(root.join("projekte")));

        // Opened inside it (from the list): shown below the entry.
        tree.update(cx, |t, cx| t.reveal(b, cx));
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Favorite(0), node: b }));
        tree.read_with(cx, |t, _| {
            assert!(nodes(t).contains(&(b, 3, q0)), "{:?}", t.rows);
            assert!(t.node_row(b).is_none() && !t.expanded.contains(&drive), "not in its own place");
        });

        // ← up, folding on the way, to the entry – and no further.
        cx.simulate_keystrokes("left");
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Favorite(0), node: a }));
        cx.simulate_keystrokes("left left");
        assert_eq!(selected(cx), Some(Selection::Favorite(0)), "up to the entry");
        cx.simulate_keystrokes("left");
        assert!(tree.read_with(cx, |t, _| below_entries(t).is_empty()), "the entry folded");
        cx.simulate_keystrokes("left");
        assert_eq!(selected(cx), Some(Selection::Favorite(0)), "no further");

        // "b" lies in the second entry too: it stays below the one gone in by.
        tree.update(cx, |t, cx| t.reveal(b, cx));
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Favorite(0), node: b }));
        tree.read_with(cx, |t, _| assert!(!below_entries(t).iter().any(|&(_, _, via)| via == q1), "the second stays folded"));
        // Gone in by the second: below it – each with what is unfolded in it.
        tree.update(cx, |t, cx| {
            t.activate_row(Row::Favorite(1), cx);
            t.reveal(b, cx);
        });
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Favorite(1), node: b }));
        tree.read_with(cx, |t, _| assert!(nodes(t).contains(&(b, 2, q1)) && nodes(t).contains(&(b, 3, q0)), "{:?}", t.rows));

        // Outside: in its own place.
        tree.update(cx, |t, cx| t.reveal(anderes, cx));
        assert_eq!(selected(cx), Some(Selection::Node(anderes)));
        assert!(tree.read_with(cx, |t, _| t.expanded.contains(&drive)));

        // By place: the entry's own folder is the entry; in its own place, or
        // by a place not pinned, the folder's own place.
        tree.update(cx, |t, cx| t.reveal_in(projekte, &Place::Favorite(root.join("projekte")), cx));
        assert_eq!(selected(cx), Some(Selection::Favorite(0)));
        tree.update(cx, |t, cx| t.reveal_in(b, &Place::Own, cx));
        assert_eq!(selected(cx), Some(Selection::Node(b)));
        tree.update(cx, |t, cx| t.reveal_in(b, &Place::Favorite(root.join("projekte/a")), cx));
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Favorite(1), node: b }));
        tree.update(cx, |t, cx| t.reveal_in(b, &Place::Favorite(root.join("nirgends")), cx));
        assert_eq!(selected(cx), Some(Selection::Node(b)));

        // The first unpinned while in the second: the second moves up with
        // what is unfolded in it and the selection; the first's go.
        tree.update(cx, |t, cx| {
            t.reveal_in(b, &Place::Favorite(root.join("projekte/a")), cx);
            t.unpin(0, cx);
        });
        assert_eq!(selected(cx), Some(Selection::Below { anchor: Anchor::Favorite(0), node: b }));
        tree.read_with(cx, |t, _| assert_eq!(below_entries(t), [(b, 2, q0)], "{:?}", t.rows));
        // Unpinned while in it: in its own place.
        tree.update(cx, |t, cx| t.unpin(0, cx));
        assert_eq!(selected(cx), Some(Selection::Node(b)));
        tree.read_with(cx, |t, _| {
            assert!(t.node_row(b).is_some() && below_entries(t).is_empty());
            assert_eq!(t.rows[1], Row::Favorite(0), "“c” is left");
            assert_eq!(t.favorites.len(), 1);
        });
    }
}

#[cfg(test)]
mod drag_tests {
    use super::FolderTree;
    use crate::model::{DropTarget, SharedTree};
    use gpui_kit::{Bounds, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    /// A drop: the folder, the paths dropped on it.
    type Drop = (PathBuf, Vec<PathBuf>);

    /// Grabs the row's right end – far from the folder's name – and drags
    /// it down a little; the pointer where it ends.
    fn start_drag(row: Bounds<Pixels>, cx: &mut VisualTestContext) -> Point<Pixels> {
        let grab = point(row.right() - px(60.), row.center().y);
        cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::none());
        for step in 1..=3 {
            cx.simulate_mouse_move(grab + point(px(0.), px(10. * step as f32)), Some(MouseButton::Left), Modifiers::none());
        }
        cx.run_until_parked();
        grab + point(px(0.), px(30.))
    }

    /// A folder dragged from the tree shows its box beside the pointer,
    /// wherever in the wide row it was grabbed. [Esc] calls the drag off:
    /// let go over another folder, nothing is dropped – without [Esc] it is
    /// (drawn in a window never shown).
    #[gpui_kit::test]
    fn the_box_follows_the_pointer_and_esc_calls_the_drag_off(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-drag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["a/b", "a/c"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let (b, c) = (scanned.find_path(&root.join("a/b")).unwrap(), scanned.find_path(&root.join("a/c")).unwrap());
        let shared = SharedTree::new(scanned, platzwart_core::ALL);
        let dropped: Rc<RefCell<Vec<Drop>>> = Rc::default();
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            let (record, paths) = (dropped.clone(), shared.clone());
            tree.set_handlers(
                Rc::new(|_, _, _, _| {}),
                Rc::new(move |DropTarget::Folder(to), dragged, _, _| record.borrow_mut().push((paths.borrow().path(to), dragged))),
            );
            tree.set_tree(shared.clone(), cx);
            tree.reveal(b, cx);
            tree
        });
        let _escape = cx.update(|_, cx| crate::model::cancel_drags_on_escape(cx));
        cx.run_until_parked();
        let (b_row, c_row) = tree.read_with(cx, |t, _| (t.node_row(b).unwrap(), t.node_row(c).unwrap()));
        let row = |ix: usize, cx: &mut VisualTestContext| cx.debug_bounds(format!("folder-row-{ix}").leak()).expect("the row is drawn");
        let (b_bounds, c_bounds) = (row(b_row, cx), row(c_row, cx));

        let pointer = start_drag(b_bounds, cx);
        assert!(cx.update(|_, cx| cx.has_active_drag()), "dragging");
        let drawn = cx.debug_bounds("drag-preview").expect("the box is drawn");
        let beside = drawn.origin - pointer;
        assert!(
            (px(10.)..px(20.)).contains(&beside.x) && (px(0.)..px(12.)).contains(&beside.y),
            "the box right below the pointer: {drawn:?}, pointer {pointer:?}"
        );

        cx.simulate_keystrokes("escape");
        assert!(!cx.update(|_, cx| cx.has_active_drag()), "[Esc] ended the drag");
        cx.simulate_mouse_move(c_bounds.center(), Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(c_bounds.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("drag-preview").is_none(), "the box is gone");
        assert!(dropped.borrow().is_empty(), "nothing dropped: {:?}", dropped.borrow());

        // Without [Esc], let go over "c", "b" goes there.
        start_drag(b_bounds, cx);
        cx.simulate_mouse_move(c_bounds.center(), Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(c_bounds.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*dropped.borrow(), [(root.join("a").join("c"), vec![root.join("a").join("b")])]);
    }

    /// A recent folder dragged onto Quick access is pinned there (drawn in
    /// a window never shown; nothing is saved).
    #[gpui_kit::test]
    fn a_recent_folder_dragged_into_quick_access(cx: &mut TestAppContext) {
        use super::Row;
        use crate::favorites::Favorite;
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-recent-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        let scanned = platzwart_core::scan(&root).unwrap();
        let b = scanned.find_path(&root.join("a/b")).unwrap();
        let shared = SharedTree::new(scanned, platzwart_core::ALL);
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            tree.set_tree(shared.clone(), cx);
            tree.record_visit(b, cx);
            tree
        });
        cx.run_until_parked();
        let recent = tree.read_with(cx, |t, _| t.rows.iter().position(|r| *r == Row::Visit(b)).expect("b is recent"));
        let row = |ix: usize, cx: &mut VisualTestContext| cx.debug_bounds(format!("folder-row-{ix}").leak()).expect("the row is drawn");
        let (recent, quick_access) = (row(recent, cx), row(0, cx));

        start_drag(recent, cx);
        assert!(cx.update(|_, cx| cx.has_active_drag()), "a recent folder can be dragged");
        cx.simulate_mouse_move(quick_access.center(), Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(quick_access.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let pinned = tree.read_with(cx, |t, _| t.favorites.clone());
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(pinned, [Favorite { label: "b".into(), path: root.join("a").join("b") }]);
    }
}

#[cfg(test)]
mod thread_tests {
    use super::{FolderTree, Row};
    use gpui_kit::{AppContext as _, Context, Entity, Focusable as _, IntoElement, Modifiers, ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext, Window};
    use platzwart_core::{ALL, FsTree};

    /// A scanned folder with `folders` in it.
    fn scanned(name: &str, folders: &[&str]) -> (FsTree, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("platzwart-tree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in folders {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        (tree, root)
    }

    /// The names of the folders in the rows below the drives.
    fn below(t: &FolderTree) -> Vec<String> {
        let tree = t.tree.as_ref().unwrap().borrow();
        t.rows.iter().filter_map(|r| match r {
            Row::Node { node, depth: 2.., .. } => Some(tree.name(*node).to_string()),
            _ => None,
        })
        .collect()
    }

    /// The rows of folders unfolded with many in them are made on a thread
    /// (here: from three on): the panel shows the rows as they were until
    /// they come; asked for again meanwhile, they are made once more after.
    /// A new tree meanwhile: what was made for the old one never shows.
    #[gpui_kit::test]
    fn many_folders_are_made_on_a_thread(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (first, root) = scanned("thread", &["a", "b", "c", "d"]);
        let top = first.find_path(&root).unwrap();
        let first = crate::model::SharedTree::new(first, ALL);
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut t = FolderTree::new(cx);
            t.make_on_threads_from(3);
            t
        });
        tree.update(cx, |t, cx| {
            t.set_tree(first.clone(), cx);
            assert!(t.rows.contains(&Row::Node { node: top, depth: 1, via: None }), "few: at once");
            assert_eq!(t.thread_making(), (false, 0));
            t.expanded.insert(top);
            t.refresh(cx);
            assert_eq!(t.thread_making(), (true, 1), "many: on a thread");
            assert!(below(t).is_empty(), "the rows as they were meanwhile");
            t.refresh(cx);
            assert_eq!(t.thread_making(), (true, 1), "one at a time");
        });
        cx.run_until_parked();
        tree.update(cx, |t, _| {
            assert_eq!(below(t), ["a", "b", "c", "d"]);
            assert_eq!(t.thread_making(), (false, 2), "made once more after");
        });

        // Made for the old tree while a new one comes: never shown.
        tree.update(cx, |t, cx| {
            t.refresh(cx);
            assert!(t.thread_making().0);
            let (second, _) = scanned("thread-new", &["x"]);
            t.set_tree(crate::model::SharedTree::new(second, ALL), cx);
            assert!(!t.thread_making().0, "the new tree's few at once");
        });
        cx.run_until_parked();
        tree.update(cx, |t, _| {
            let tree = t.tree.as_ref().unwrap().borrow();
            let names: Vec<String> = t.rows.iter().filter_map(|r| match r {
                Row::Node { node, .. } => Some(tree.name(*node).to_string()),
                _ => None,
            })
            .collect();
            assert!(names.iter().all(|n| !["a", "b", "c", "d"].contains(&n.as_str())), "{names:?}");
            assert!(names.iter().any(|n| n.contains("thread-new")), "the new tree: {names:?}");
        });
    }

    /// The favorites (and the subst drives, the folders visited last) are
    /// looked for in the tree once, not each time the rows are made anew –
    /// a big folder on the way would be gone through each time; again only
    /// once gone, or in a new tree. Those not there are looked for each time.
    #[gpui_kit::test]
    fn places_are_looked_for_once(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (first, root) = scanned("places", &["a/b", "c"]);
        let b = first.find_path(&root.join("a/b")).unwrap();
        let first = crate::model::SharedTree::new(first, ALL);
        let (tree, cx) = cx.add_window_view(|_, cx| FolderTree::new(cx));
        tree.update(cx, |t, cx| {
            t.visits = crate::visits::Visits::default();
            t.favorites.push(crate::favorites::for_path(&root.join("a/b")));
            t.favorites.push(crate::favorites::for_path(&root.join("nirgends")));
            t.set_tree(first.clone(), cx);
            assert_eq!(t.resolved, [Some(b), None]);
            let looked = t.lookups;
            for _ in 0..3 {
                t.refresh(cx);
            }
            assert_eq!(t.resolved, [Some(b), None]);
            assert_eq!(t.lookups - looked, 3, "only the one not there, each time");

            first.borrow_mut().remove(b);
            t.refresh(cx);
            assert_eq!(t.resolved, [None, None], "gone: looked for again");

            let (second, _) = scanned("places", &["a/b"]);
            let b = second.find_path(&root.join("a/b")).unwrap();
            t.set_tree(crate::model::SharedTree::new(second, ALL), cx);
            assert_eq!(t.resolved, [Some(b), None], "a new tree");
        });
    }

    /// A tree of `alpha` (2 MB, with `sub` of a few bytes), `beta` and
    /// `gamma` (a few bytes each) below one drive, unfolded, in a window
    /// with the tab row's buttons above it (never shown).
    fn value_tree<'a>(cx: &'a mut TestAppContext, name: &str) -> (Entity<FolderTree>, &'a mut VisualTestContext) {
        use gpui_kit::component::dock::PanelId;
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-tree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, size) in [("alpha/a.bin", 2_000_000), ("alpha/sub/x.txt", 5), ("beta/1.txt", 10), ("gamma/2.txt", 20)] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::File::create(path).unwrap().set_len(size).unwrap();
        }
        let scanned = platzwart_core::scan(&root).unwrap();
        let alpha = scanned.find_path(&root.join("alpha")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let top = scanned.node(scanned.root()).first_child;
        let shared = crate::model::SharedTree::new(scanned, ALL);
        struct Host(Entity<FolderTree>);
        impl Render for Host {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let bar = crate::panels::bar(PanelId::from(self.0.entity_id())).map(|bar| bar(window, cx));
                gpui_kit::div().size_full().children(bar).child(self.0.clone())
            }
        }
        let (host, cx) = cx.add_window_view(|_, cx| Host(cx.new(FolderTree::new)));
        cx.simulate_resize(gpui_kit::size(gpui_kit::px(500.), gpui_kit::px(600.)));
        let tree = host.read_with(cx, |h, _| h.0.clone());
        tree.update(cx, |t, cx| {
            t.set_tree(shared.clone(), cx);
            t.expanded.insert(top);
            t.expanded.insert(alpha);
            t.refresh(cx);
        });
        cx.run_until_parked();
        (tree, cx)
    }

    /// The funnel beside the sort button filters the folders below the
    /// drives by the value column – here their sizes, in ranges, with how
    /// many folders shown have each. Checked, the tree follows at once: a
    /// folder left out goes with all it holds. While it is open, letters go
    /// into its search, not to the tree; Escape gives them back. Sorted by
    /// something else, the column shows other values: the filter is gone.
    #[gpui_kit::test]
    fn the_value_column_filters_the_folders(cx: &mut TestAppContext) {
        use super::{Order, SortBy};
        use crate::value_filter::size_bucket;
        let (tree, cx) = value_tree(cx, "value-filter");
        assert_eq!(tree.read_with(cx, |t, _| below(t)), ["alpha", "sub", "beta", "gamma"]);

        let funnel = cx.debug_bounds("tree-value-filter").expect("the funnel in the tab row");
        cx.simulate_click(funnel.center(), Modifiers::none());
        cx.run_until_parked();
        let filter = tree.read_with(cx, |t, _| t.value_filter()).expect("open");
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [(size_bucket(10), 3), (size_bucket(2_000_000), 1)]);

        let before = tree.read_with(cx, |t, _| t.selected);
        cx.simulate_input("g");
        assert_eq!(tree.read_with(cx, |t, _| t.selected), before, "the tree did not jump to gamma");
        cx.simulate_keystrokes("backspace");

        let row = cx.debug_bounds("value-filter-row-0").expect("the small ones");
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(tree.read_with(cx, |t, _| below(t)), ["beta", "gamma"], "live; sub goes with alpha");

        cx.simulate_keystrokes("escape");
        assert!(tree.read_with(cx, |t, _| t.value_filter().is_none()), "closed");
        let focused = cx.update(|window, cx| tree.read(cx).focus_handle(cx).is_focused(window));
        assert!(focused, "the keys back with the tree");
        assert_eq!(tree.read_with(cx, |t, _| below(t)), ["beta", "gamma"], "the filter stays");

        tree.update(cx, |t, cx| t.set_order(Order { by: SortBy::Size, descending: false }, cx));
        assert_eq!(tree.read_with(cx, |t, _| below(t)), ["beta", "gamma", "alpha", "sub"], "another value: unfiltered");
        assert!(tree.read_with(cx, |t, _| t.values.is_none()));
        tree.update(cx, |t, cx| t.set_order(Order::default(), cx));
    }

    /// With many folders unfolded the values are counted on a thread
    /// ("Loading …" meanwhile), with few right away.
    #[gpui_kit::test]
    fn the_values_are_counted_on_a_thread(cx: &mut TestAppContext) {
        let (tree, cx) = value_tree(cx, "value-count");
        let open = |cx: &mut VisualTestContext| {
            tree.update_in(cx, |t, window, cx| t.open_value_filter(gpui_kit::point(gpui_kit::px(40.), gpui_kit::px(10.)), window, cx));
            tree.read_with(cx, |t, _| t.value_filter()).expect("open at once")
        };
        tree.update(cx, |t, _| t.make_on_threads_from(1));
        let filter = open(cx);
        assert!(filter.read_with(cx, |f, cx| f.is_counting(cx)), "counting on a thread");
        assert_eq!(tree.read_with(cx, |t, _| t.thread_counts), 1);
        cx.run_until_parked();
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)).len(), 2);

        tree.update(cx, |t, _| t.make_on_threads_from(super::THREAD_FROM));
        let filter = open(cx);
        assert!(!filter.read_with(cx, |f, cx| f.is_counting(cx)), "few: counted right away");
        assert_eq!(tree.read_with(cx, |t, _| t.thread_counts), 1);
    }
}

#[cfg(test)]
mod changed_tests {
    use super::{FolderEvent, FolderTree, Row, Section};
    use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
    use platzwart_core::activity::Recent;
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use std::time::SystemTime;

    fn drawn(cx: &mut VisualTestContext, selector: &str) -> Option<gpui_kit::Bounds<gpui_kit::Pixels>> {
        cx.debug_bounds(selector.to_string().leak())
    }

    fn click(cx: &mut VisualTestContext, selector: &str) {
        let bounds = drawn(cx, selector).unwrap_or_else(|| panic!("{selector} drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn recent(root: &Path, names: &[&str]) -> Vec<Recent> {
        names.iter().map(|name| Recent { path: root.join(name), at: SystemTime::now() }).collect()
    }

    /// The rows below the heading of the recent folders.
    fn below_heading(tree: &Entity<FolderTree>, cx: &mut VisualTestContext) -> Vec<Row> {
        tree.read_with(cx, |t, _| {
            let Some(at) = t.rows.iter().position(|r| *r == Row::Heading(Section::Recent)) else { return Vec::new() };
            t.rows[at + 1..].iter().take_while(|r| matches!(r, Row::Visit(_) | Row::Changed(_))).copied().collect()
        })
    }

    /// Beside the recent folders, the files changed last ("Recently
    /// changed"), the newest at the top – below the folders those beyond
    /// them. A click on a file shows it in its folder, one on the title
    /// opens or closes the Changes panel; the rate shows only when asked
    /// for. The arrow folds both columns. Hidden under View, the folders
    /// are as before; the folders hidden, the files take the whole width.
    #[gpui_kit::test]
    fn the_files_changed_beside_the_recent_folders(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-changed-column-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("projekte")).unwrap();
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let folder = scanned.find_path(&root.join("projekte")).unwrap();
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);
        let (tree, cx) = cx.add_window_view(|_, cx| {
            let mut tree = FolderTree::new(cx);
            tree.set_tree(shared.clone(), cx);
            tree
        });
        cx.simulate_resize(size(px(500.), px(900.)));
        let events: Rc<RefCell<Vec<String>>> = Rc::default();
        let record = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&tree, move |_, event: &FolderEvent, _| match event {
                FolderEvent::ShowFile(path) => record.borrow_mut().push(format!("show {}", path.display())),
                FolderEvent::ChangesPanel(open) => record.borrow_mut().push(format!("panel {open}")),
                _ => {}
            })
            .detach();
        });
        let last = |events: &Rc<RefCell<Vec<String>>>| events.borrow().last().cloned().unwrap_or_default();

        // Nothing visited, nothing changed yet: the heading shows anyway,
        // so the panel can be opened.
        cx.run_until_parked();
        assert!(drawn(cx, "changed-title").is_some(), "the column's title");
        assert_eq!(below_heading(&tree, cx), []);

        tree.update(cx, |t, cx| {
            t.record_visit(folder, cx);
            t.set_activity(recent(&root, &["a.txt", "b.log", "c.dat"]), 2.5, cx);
        });
        cx.run_until_parked();
        assert_eq!(below_heading(&tree, cx), [Row::Visit(folder), Row::Changed(1), Row::Changed(2)]);
        let visit_row = tree.read_with(cx, |t, _| t.rows.iter().position(|r| *r == Row::Visit(folder)).unwrap());
        let folder_cell = drawn(cx, &format!("folder-row-{visit_row}")).expect("the folder keeps its row's name");
        let file_cell = drawn(cx, "changed-file-0").expect("the newest file beside it");
        assert!(file_cell.left() >= folder_cell.right() - px(1.) && file_cell.top() == folder_cell.top(), "{folder_cell:?} {file_cell:?}");
        assert!(drawn(cx, "changed-file-2").is_some(), "below the folder");

        click(cx, "changed-file-1");
        assert_eq!(last(&events), format!("show {}", root.join("b.log").display()));
        click(cx, "changed-title");
        assert_eq!(last(&events), "panel true");
        tree.update(cx, |t, cx| t.set_changes_panel(true, cx));
        click(cx, "changed-title");
        assert_eq!(last(&events), "panel false", "open, it closes");

        // The rate only when asked for.
        assert!(drawn(cx, "changed-rate").is_none());
        cx.update(|_, cx| crate::changes::set_options(crate::changes::Options { rate: true, ..crate::changes::options(cx) }, cx));
        cx.run_until_parked();
        assert!(drawn(cx, "changed-rate").is_some(), "asked for");

        // Fewer files: fewer rows.
        tree.update(cx, |t, cx| t.set_activity(recent(&root, &["a.txt"]), 0.0, cx));
        cx.run_until_parked();
        assert_eq!(below_heading(&tree, cx), [Row::Visit(folder)]);
        assert!(drawn(cx, "changed-file-1").is_none());

        // The arrow folds both.
        click(cx, "recent-fold");
        assert_eq!(below_heading(&tree, cx), []);
        assert!(drawn(cx, "changed-file-0").is_none());
        click(cx, "recent-fold");
        assert_eq!(below_heading(&tree, cx), [Row::Visit(folder)]);

        // Hidden: the recent folders as before.
        tree.update(cx, |t, cx| t.set_shown(Section::Changed, false, cx));
        cx.run_until_parked();
        assert!(drawn(cx, "changed-title").is_none() && drawn(cx, "changed-file-0").is_none());
        assert_eq!(below_heading(&tree, cx), [Row::Visit(folder)]);
        assert!(drawn(cx, &format!("folder-row-{visit_row}")).is_some());

        // The recent folders hidden: the files alone.
        tree.update(cx, |t, cx| {
            t.set_shown(Section::Changed, true, cx);
            t.set_shown(Section::Recent, false, cx);
            t.set_activity(recent(&root, &["a.txt", "b.log"]), 0.0, cx);
        });
        cx.run_until_parked();
        assert_eq!(below_heading(&tree, cx), [Row::Changed(0), Row::Changed(1)]);
        click(cx, "changed-file-0");
        assert_eq!(last(&events), format!("show {}", root.join("a.txt").display()));
    }
}
