//! The file table: contents of the selected folder (optionally restricted to
//! search hits), or all hits flat. Explorer columns plus size share; sizes
//! grow while the scan runs. Explorer-style multi-selection, and optional
//! grouping by recency like Windows' Downloads folder.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::search::Exclusions;
use platzwart_core::{FsTree, NodeId, NodeKind, format};

use crate::folder_tree::folder_menu;
use crate::icons::{self, IconCache, SharedIcons};
use crate::model::{
    self, Command, CommandHandler, DateGroup, DragEntries, DragPreview, DropHandler, DropTarget, SharedTree,
};
use crate::shell;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Col {
    Name,
    Folder,
    Size,
    Share,
    Type,
    Modified,
    Files,
}

const FOLDER_COLUMNS: &[Col] = &[Col::Name, Col::Size, Col::Share, Col::Type, Col::Modified, Col::Files];
const FLAT_COLUMNS: &[Col] = &[Col::Name, Col::Folder, Col::Size, Col::Type, Col::Modified];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListMode {
    Folder(NodeId),
    /// Search hits as one list.
    Flat(Vec<NodeId>),
}

#[derive(Clone, Copy)]
struct SortOrder {
    col: Col,
    descending: bool,
}

/// Marking a range by dragging from outside the names.
struct Marquee {
    anchor: NodeId,
    /// What was selected before (kept with Strg).
    base: HashSet<NodeId>,
    last: Option<NodeId>,
}

/// A line of the table: a group heading or an entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Group { group: DateGroup, count: usize, size: u64 },
    Entry(NodeId),
}

pub struct FileList {
    tree: Option<SharedTree>,
    mode: ListMode,
    /// While searching: only hits and folders containing hits.
    filter: Option<Rc<HashSet<NodeId>>>,
    /// Entries hidden by the exclusions (also without a search).
    exclusions: Option<Rc<Exclusions>>,
    /// All entries in display order (also those in collapsed groups).
    entries: Vec<NodeId>,
    rows: Vec<Row>,
    sort: SortOrder,
    grouped: bool,
    collapsed: HashSet<DateGroup>,
    selection: HashSet<NodeId>,
    anchor: Option<NodeId>,
    cursor: Option<NodeId>,
    on_command: Option<CommandHandler>,
    on_drop: Option<DropHandler>,
    icons: Option<SharedIcons>,
    /// Set by the name cell's mouse-down, read by the row's right after.
    press_on_name: bool,
    /// Set by row and heading mouse-downs, so the panel can tell a click
    /// on the empty area below the rows.
    press_handled: bool,
    marquee: Option<Marquee>,
}

impl FileList {
    pub fn new() -> Self {
        Self {
            tree: None,
            mode: ListMode::Folder(0),
            filter: None,
            exclusions: None,
            entries: Vec::new(),
            rows: Vec::new(),
            sort: SortOrder { col: Col::Name, descending: false },
            grouped: false,
            collapsed: HashSet::new(),
            selection: HashSet::new(),
            anchor: None,
            cursor: None,
            on_command: None,
            on_drop: None,
            icons: None,
            press_on_name: false,
            press_handled: false,
            marquee: None,
        }
    }

    pub fn set_icons(&mut self, icons: SharedIcons) {
        self.icons = Some(icons);
    }

    pub fn set_handlers(&mut self, command: CommandHandler, drop: DropHandler) {
        self.on_command = Some(command);
        self.on_drop = Some(drop);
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
    /// differ between folder and flat view.
    pub fn set_mode(&mut self, mode: ListMode) {
        if mode != self.mode {
            self.clear_selection();
        }
        self.mode = mode;
        self.rebuild();
    }

    pub fn set_filter(&mut self, filter: Option<Rc<HashSet<NodeId>>>) {
        self.filter = filter;
        self.rebuild();
    }

    pub fn set_exclusions(&mut self, exclusions: Option<Rc<Exclusions>>) {
        self.exclusions = exclusions;
        self.rebuild();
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
        self.rows.iter().position(|&r| r == Row::Entry(node))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn entries(&self) -> &[NodeId] {
        &self.entries
    }

    fn entry_at(&self, row: usize) -> Option<NodeId> {
        match self.rows.get(row)? {
            Row::Entry(node) => Some(*node),
            Row::Group { .. } => None,
        }
    }

    /// Re-read the rows from the (possibly grown) tree, sorted and grouped;
    /// selected entries that are gone are dropped from the selection.
    pub fn rebuild(&mut self) {
        self.entries.clear();
        self.rows.clear();
        let Some(tree) = &self.tree else { return };
        let tree = tree.borrow();
        match &self.mode {
            ListMode::Folder(id) => {
                let filter = self.filter.as_deref();
                let excluded = |c: &NodeId| {
                    let n = tree.node(*c);
                    self.exclusions.as_deref().is_some_and(|e| e.excludes(tree.name(*c), n.is_dir(), n.size))
                };
                self.entries.extend(
                    tree.live_children(*id).filter(|c| filter.is_none_or(|f| f.contains(c)) && !excluded(c)),
                )
            }
            ListMode::Flat(hits) => self.entries.extend(
                hits.iter()
                    .copied()
                    .filter(|&n| !tree.ancestors_and_self(n).any(|a| tree.node(a).removed)),
            ),
        }
        sort_rows(&tree, &mut self.entries, self.sort);

        if self.grouped {
            let today = chrono::Local::now().date_naive();
            let groups: HashMap<NodeId, DateGroup> =
                self.entries.iter().map(|&n| (n, DateGroup::of(model::recency(&tree, n), today))).collect();
            // Stable: keeps the sort order inside each group.
            self.entries.sort_by_key(|n| groups[n]);
            if self.sort.col == Col::Modified && !self.sort.descending {
                // Oldest first: groups in reverse, "Unbekannt" stays last.
                self.entries.sort_by_key(|n| std::cmp::Reverse(groups[n] as u8 % DateGroup::Unknown as u8));
            }
            let mut start = 0;
            while start < self.entries.len() {
                let group = groups[&self.entries[start]];
                let end = start + self.entries[start..].iter().take_while(|n| groups[n] == group).count();
                let members = &self.entries[start..end];
                let size = members.iter().map(|&n| tree.node(n).size).sum();
                self.rows.push(Row::Group { group, count: members.len(), size });
                if !self.collapsed.contains(&group) {
                    self.rows.extend(members.iter().map(|&n| Row::Entry(n)));
                }
                start = end;
            }
        } else {
            self.rows.extend(self.entries.iter().map(|&n| Row::Entry(n)));
        }

        let present: HashSet<NodeId> = self.entries.iter().copied().collect();
        self.selection.retain(|n| present.contains(n));
        if self.cursor.is_some_and(|c| !present.contains(&c)) {
            self.cursor = None;
        }
    }

    // --- selection ------------------------------------------------------------

    /// Selected entries in display order.
    pub fn selection(&self) -> Vec<NodeId> {
        self.entries.iter().copied().filter(|n| self.selection.contains(n)).collect()
    }

    pub fn cursor(&self) -> Option<NodeId> {
        self.cursor
    }

    /// Mouse down outside the name: clear (or with Strg keep) the selection
    /// and start marking a range by dragging.
    fn start_marquee(&mut self, node: NodeId, modifiers: Modifiers) {
        let additive = modifiers.control || modifiers.platform && cfg!(target_os = "macos");
        let base = if additive { self.selection.clone() } else { HashSet::new() };
        self.selection = base.clone();
        self.marquee = Some(Marquee { anchor: node, base, last: None });
    }

    /// The pointer moved over `node`: mark everything from the start row to
    /// here. Returns whether the selection changed.
    fn extend_marquee(&mut self, node: NodeId, pressed: Option<MouseButton>) -> bool {
        let Some(marquee) = &mut self.marquee else { return false };
        if pressed != Some(MouseButton::Left) {
            // The button went up outside the table.
            self.marquee = None;
            return false;
        }
        if marquee.last == Some(node) {
            return false;
        }
        marquee.last = Some(node);
        let (anchor, mut selection) = (marquee.anchor, marquee.base.clone());
        let (Some(a), Some(b)) = (self.row_of(anchor), self.row_of(node)) else { return false };
        selection.extend((a.min(b)..=a.max(b)).filter_map(|r| self.entry_at(r)));
        self.selection = selection;
        self.anchor = Some(anchor);
        self.cursor = Some(node);
        true
    }

    /// A click that no row or heading handled: on the empty area below the
    /// last entry. Clears the selection, like Explorer.
    pub fn background_pressed(&mut self) -> bool {
        if std::mem::take(&mut self.press_handled) {
            return false;
        }
        self.marquee = None;
        let had = !self.selection.is_empty();
        self.clear_selection();
        had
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
        let position = |n: NodeId| self.entries.iter().position(|&e| e == n);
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
    fn click(&mut self, node: NodeId, modifiers: Modifiers) {
        if modifiers.shift {
            self.select_range_to(node, modifiers.control);
        } else if modifiers.control || modifiers.platform && cfg!(target_os = "macos") {
            self.toggle(node);
        } else {
            self.select_only(node);
        }
    }

    /// Arrow keys: move the cursor by `delta` visible entries (group
    /// headings are skipped), extending with Shift. Returns the new row.
    pub fn move_cursor(&mut self, delta: isize, extend: bool) -> Option<usize> {
        let visible: Vec<usize> =
            (0..self.rows.len()).filter(|&r| matches!(self.rows[r], Row::Entry(_))).collect();
        if visible.is_empty() {
            return None;
        }
        let current = self.cursor.and_then(|c| self.row_of(c)).and_then(|r| visible.iter().position(|&v| v == r));
        let last = visible.len() as isize - 1;
        let index = match current {
            Some(i) => (i as isize).saturating_add(delta).clamp(0, last) as usize,
            None => 0,
        };
        let row = visible[index];
        let node = self.entry_at(row)?;
        if extend {
            self.select_range_to(node, false);
        } else {
            self.select_only(node);
        }
        Some(row)
    }

    // --- display ----------------------------------------------------------------

    fn columns(&self) -> &'static [Col] {
        match self.mode {
            ListMode::Folder(_) => FOLDER_COLUMNS,
            ListMode::Flat(_) => FLAT_COLUMNS,
        }
    }

    fn text(&self, tree: &FsTree, node: NodeId, col: Col) -> String {
        let n = tree.node(node);
        match col {
            Col::Name => tree.display_name(node).to_string(),
            Col::Folder => tree.path(n.parent).display().to_string(),
            Col::Size if n.kind == NodeKind::Link => String::new(),
            Col::Size => format::bytes(n.size),
            Col::Share => format::percent(tree.share_of_parent(node)),
            Col::Type => model::type_name(tree, node),
            Col::Modified => model::format_date(model::recency(tree, node)),
            Col::Files if n.is_dir() => format::count(n.files),
            Col::Files => String::new(),
        }
    }

    fn dropped(&self, target: NodeId, paths: Vec<std::path::PathBuf>, window: &mut Window, cx: &mut App) {
        if let Some(handler) = self.on_drop.clone() {
            window.defer(cx, move |window, cx| handler(DropTarget::Folder(target), paths, window, cx));
        }
    }

    fn run(&self, command: Command, node: NodeId, window: &mut Window, cx: &mut App) {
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

fn sort_rows(tree: &FsTree, rows: &mut [NodeId], sort: SortOrder) {
    // Folders first, like Explorer, for every column.
    let files_last = |id: &NodeId| !tree.node(*id).is_dir();
    match sort.col {
        Col::Name => rows.sort_by_cached_key(|id| (files_last(id), tree.display_name(*id).to_lowercase())),
        Col::Folder => rows.sort_by_cached_key(|id| tree.path(tree.node(*id).parent)),
        Col::Size | Col::Share => rows.sort_by_key(|id| (files_last(id), tree.node(*id).size)),
        Col::Type => rows.sort_by_cached_key(|id| (files_last(id), model::type_name(tree, *id))),
        Col::Modified => rows.sort_by_key(|id| (files_last(id), model::recency(tree, *id))),
        Col::Files => rows.sort_by_key(|id| (files_last(id), tree.node(*id).files)),
    }
    if sort.descending {
        // Keep folders first when reversing.
        let split = rows.iter().position(|id| !tree.node(*id).is_dir()).unwrap_or(rows.len());
        rows[..split].reverse();
        rows[split..].reverse();
    }
}

impl TableDelegate for FileList {
    fn columns_count(&self, _: &App) -> usize {
        self.columns().len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let col = self.columns()[col_ix];
        let column = match col {
            Col::Name => Column::new("name", "Name").width(px(320.)),
            Col::Folder => Column::new("folder", "Ordner").width(px(320.)),
            Col::Size => Column::new("size", "Größe").width(px(95.)).text_right(),
            Col::Share => Column::new("share", "Anteil").width(px(120.)),
            Col::Type => Column::new("type", "Typ").width(px(150.)),
            Col::Modified => Column::new("modified", "Zuletzt geändert").width(px(135.)),
            Col::Files => Column::new("files", "Dateien").width(px(85.)).text_right(),
        };
        if col == self.sort.col {
            if self.sort.descending { column.descending() } else { column.ascending() }
        } else {
            column.sortable()
        }
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        let col = self.columns()[col_ix];
        self.sort = match sort {
            ColumnSort::Default => SortOrder { col: Col::Name, descending: false },
            ColumnSort::Ascending => SortOrder { col, descending: false },
            ColumnSort::Descending => SortOrder { col, descending: true },
        };
        self.rebuild();
        cx.notify();
    }

    fn render_header(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        // Clicks on the column titles (sorting) keep the selection.
        div().id("header").on_mouse_down(
            MouseButton::Left,
            cx.listener(|table, _: &MouseDownEvent, _, _| table.delegate_mut().press_handled = true),
        )
    }

    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        let node = match self.rows.get(row_ix) {
            Some(Row::Group { group, .. }) => return self.render_group_row(row_ix, *group, cx),
            Some(Row::Entry(node)) => *node,
            None => return div().id(("row", row_ix)),
        };
        let row = div().id(("row", row_ix));
        let Some(tree) = self.tree.clone() else { return row };
        let tree = tree.borrow();
        let theme = cx.theme();
        let (selected_bg, accent) = (theme.list_active, theme.accent);
        let selected = self.selection.contains(&node);
        let is_dir = tree.node(node).is_dir();

        // The name (see render_td) selects and drags; anywhere else in the
        // row clears the selection and dragging marks a range, like Explorer.
        row.when(selected, |this| this.bg(selected_bg))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                    let list = table.delegate_mut();
                    list.press_handled = true;
                    let on_name = std::mem::take(&mut list.press_on_name);
                    if !on_name {
                        list.start_marquee(node, event.modifiers);
                    } else if event.click_count >= 2 {
                        list.select_only(node);
                        list.run(Command::Open, node, window, cx);
                    } else if !(list.selection.contains(&node) && event.modifiers == Modifiers::none()) {
                        // A plain click on a selected row keeps the selection, so it can be dragged.
                        list.click(node, event.modifiers);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |table, event: &MouseMoveEvent, _, cx| {
                if table.delegate_mut().extend_marquee(node, event.pressed_button) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseUpEvent, _, cx| {
                    let list = table.delegate_mut();
                    if list.marquee.take().is_some() {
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
                        let paths = entries.paths.iter().map(|(p, _)| p.clone()).collect();
                        table.delegate().dropped(node, paths, window, cx);
                    }))
                    .on_drop(cx.listener(move |table, paths: &ExternalPaths, window, cx| {
                        cx.stop_propagation();
                        table.delegate().dropped(node, paths.paths().to_vec(), window, cx);
                    }))
            })
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let col = self.columns()[col_ix];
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
                let dragged = if self.selection.contains(&node_id) { self.selection() } else { vec![node_id] };
                let drag = DragEntries::from_nodes(&tree, dragged);
                // Only icon and name are the "file": they select and drag.
                let name = h_flex()
                    .id(("name", row_ix))
                    .max_w_full()
                    .min_w(px(0.))
                    .gap_1p5()
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|table, _: &MouseDownEvent, _, _| table.delegate_mut().press_on_name = true),
                    )
                    .on_drag(drag, |entries, _, _, cx| cx.new(|_| DragPreview(entries.label().into())))
                    .external_drag_payload(|entries: &DragEntries, _, _| {
                        Some(ExternalDragPayload::Files(FileDragPaths::new(entries.paths.clone())))
                    })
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
                            .child(format!("{text}{suffix}")),
                    );
                h_flex()
                    .w_full()
                    .overflow_hidden()
                    .when(self.grouped, |this| this.pl(px(14.)))
                    .child(name)
                    .into_any_element()
            }
            Col::Share => {
                let share = tree.share_of_parent(node_id) as f32;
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
            Col::Size | Col::Files => div()
                .w_full()
                .text_right()
                .when(incomplete, |this| this.italic().text_color(muted))
                .child(text)
                .into_any_element(),
            Col::Folder | Col::Type | Col::Modified => div()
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

    fn context_menu(&mut self, row_ix: usize, menu: PopupMenu, _: &mut Window, cx: &mut Context<TableState<Self>>) -> PopupMenu {
        let (Some(node), Some(handler), Some(tree)) =
            (self.entry_at(row_ix), self.on_command.clone(), self.tree.clone())
        else {
            return menu;
        };
        // Like Explorer: right-clicking outside the selection selects that entry.
        if !self.selection.contains(&node) {
            self.select_only(node);
            cx.notify();
        }
        let tree = tree.borrow();
        let item = |label: &'static str, command: Command| {
            let handler = handler.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| handler(command, node, window, cx))
        };
        if tree.node(node).parent == tree.root() {
            let menu = menu.item(item("Öffnen", Command::Open)).item(item("Pfad kopieren", Command::CopyPath));
            return if shell::HAS_PROPERTIES { menu.separator().item(item("Eigenschaften", Command::Properties)) } else { menu };
        }
        if tree.node(node).is_dir() {
            return folder_menu(menu, node, handler, true);
        }
        let mut menu = menu.item(item("Öffnen", Command::Open));
        if shell::HAS_OPEN_WITH {
            menu = menu.item(item("Öffnen mit …", Command::OpenWith));
        }
        menu = menu
            .item(item(shell::reveal_label(), Command::Reveal))
            .separator()
            .item(item("Ausschneiden", Command::Cut))
            .item(item("Kopieren", Command::Copy))
            .separator()
            .item(item("Pfad kopieren", Command::CopyPath))
            .item(item("Als Archiv packen …", Command::Archive))
            .separator()
            .item(item("Umbenennen", Command::Rename))
            .item(item("Löschen", Command::Trash));
        if shell::HAS_PROPERTIES {
            menu = menu.separator().item(item("Eigenschaften", Command::Properties));
        }
        menu
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let tree = self.tree.as_ref()?.borrow();
        match self.rows.get(row_ix)? {
            Row::Entry(node) => Some(self.text(&tree, *node, self.columns()[col_ix]).into()),
            Row::Group { group, count, .. } if col_ix == 0 => Some(format!("{} ({count})", group.label()).into()),
            Row::Group { .. } => None,
        }
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, cx: &App) -> String {
        self.cell_label(row_ix, col_ix, cx).map(|s| s.to_string()).unwrap_or_default()
    }
}
