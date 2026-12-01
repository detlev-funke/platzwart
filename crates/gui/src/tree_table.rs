//! The TreeSize-style view: a virtualized table whose rows are the expanded
//! part of the scanned tree, flattened depth-first.

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::tree::NO_NODE;
use platzwart_core::{FsTree, NodeId, NodeKind, format};

const INDENT: f32 = 16.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    Size,
    Share,
    Files,
    Dirs,
}

const COLUMNS: [Col; 5] = [Col::Name, Col::Size, Col::Share, Col::Files, Col::Dirs];

#[derive(Clone, Copy)]
struct Row {
    node: NodeId,
    depth: u16,
}

#[derive(Clone, Copy)]
struct SortOrder {
    col: Col,
    descending: bool,
}

impl Default for SortOrder {
    fn default() -> Self {
        Self { col: Col::Size, descending: true }
    }
}

#[derive(Default)]
pub struct TreeDelegate {
    tree: Option<Arc<FsTree>>,
    expanded: HashSet<NodeId>,
    rows: Vec<Row>,
    sort: SortOrder,
}

impl TreeDelegate {
    pub fn set_tree(&mut self, tree: Arc<FsTree>) {
        self.expanded.clear();
        self.expanded.insert(tree.root());
        self.tree = Some(tree);
        self.rebuild_rows();
    }

    pub fn node_at(&self, row_ix: usize) -> Option<NodeId> {
        self.rows.get(row_ix).map(|row| row.node)
    }

    /// Expand all ancestors of `node` and return the row that shows it.
    pub fn reveal(&mut self, node: NodeId) -> Option<usize> {
        let tree = self.tree.clone()?;
        let mut changed = false;
        let mut ancestor = tree.node(node).parent;
        while ancestor != NO_NODE {
            changed |= self.expanded.insert(ancestor);
            ancestor = tree.node(ancestor).parent;
        }
        if changed {
            self.rebuild_rows();
        }
        self.rows.iter().position(|row| row.node == node)
    }

    /// Expand or collapse the directory shown in `row_ix`.
    pub fn toggle_row(&mut self, row_ix: usize) {
        if let Some(node) = self.node_at(row_ix) {
            self.toggle(node);
        }
    }

    fn toggle(&mut self, node: NodeId) {
        let Some(tree) = &self.tree else { return };
        let n = tree.node(node);
        if !n.is_dir() || n.child_count == 0 {
            return;
        }
        if !self.expanded.remove(&node) {
            self.expanded.insert(node);
        }
        self.rebuild_rows();
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let Some(tree) = &self.tree else { return };
        let mut stack = vec![Row { node: tree.root(), depth: 0 }];
        while let Some(row) = stack.pop() {
            self.rows.push(row);
            if !self.expanded.contains(&row.node) {
                continue;
            }
            let children = sorted_children(tree, row.node, self.sort);
            // Push in reverse so the first child is popped (and shown) first.
            stack.extend(
                children
                    .into_iter()
                    .rev()
                    .map(|node| Row { node, depth: row.depth + 1 }),
            );
        }
    }
}

fn sorted_children(tree: &FsTree, node: NodeId, sort: SortOrder) -> Vec<NodeId> {
    let mut children: Vec<NodeId> = tree.node(node).children().collect();
    match sort.col {
        // The scan already stores children largest first.
        Col::Size | Col::Share if sort.descending => {}
        Col::Size | Col::Share => children.reverse(),
        Col::Name => {
            // Directories first, then case-insensitive by name.
            children.sort_by_cached_key(|&id| {
                (!tree.node(id).is_dir(), tree.name(id).to_lowercase())
            });
            if sort.descending {
                children.reverse();
            }
        }
        Col::Files | Col::Dirs => {
            let key = |id: NodeId| {
                let n = tree.node(id);
                if sort.col == Col::Files { n.files } else { n.dirs }
            };
            children.sort_by_key(|&id| key(id));
            if sort.descending {
                children.reverse();
            }
        }
    }
    children
}

impl TableDelegate for TreeDelegate {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        match COLUMNS[col_ix] {
            Col::Name => Column::new("name", "Name").width(px(300.)).sortable(),
            Col::Size => Column::new("size", "Größe")
                .width(px(90.))
                .text_right()
                .descending(),
            Col::Share => Column::new("share", "Anteil").width(px(130.)),
            Col::Files => Column::new("files", "Dateien")
                .width(px(85.))
                .text_right()
                .sortable(),
            Col::Dirs => Column::new("dirs", "Ordner")
                .width(px(75.))
                .text_right()
                .sortable(),
        }
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.sort = match sort {
            ColumnSort::Default => SortOrder::default(),
            ColumnSort::Ascending => SortOrder { col: COLUMNS[col_ix], descending: false },
            ColumnSort::Descending => SortOrder { col: COLUMNS[col_ix], descending: true },
        };
        self.rebuild_rows();
        cx.notify();
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let (Some(tree), Some(row)) = (self.tree.clone(), self.rows.get(row_ix).copied()) else {
            return div().into_any_element();
        };
        let node = tree.node(row.node);
        let theme = cx.theme();
        let muted = theme.muted_foreground;

        match COLUMNS[col_ix] {
            Col::Name => {
                let expandable = node.is_dir() && node.child_count > 0;
                let expanded = self.expanded.contains(&row.node);
                let node_id = row.node;
                let disclosure = div()
                    .id(("disclosure", row_ix))
                    .w(px(14.))
                    .flex_shrink_0()
                    .text_color(muted)
                    .when(expandable, |this| {
                        this.cursor_pointer()
                            .child(if expanded { "▾" } else { "▸" })
                            .on_click(cx.listener(move |table, _, _, cx| {
                                table.delegate_mut().toggle(node_id);
                                cx.notify();
                            }))
                    });
                let name_color = match node.kind {
                    NodeKind::Dir => theme.foreground,
                    NodeKind::File => theme.foreground.opacity(0.85),
                    NodeKind::Link => muted,
                };
                let suffix = match node.kind {
                    NodeKind::Link => " ↗",
                    _ if node.has_errors => " ⚠",
                    _ => "",
                };
                h_flex()
                    .w_full()
                    .overflow_hidden()
                    .gap_1()
                    .pl(px(INDENT * row.depth as f32))
                    .child(disclosure)
                    .child(
                        div()
                            .text_color(name_color)
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(format!("{}{suffix}", tree.name(row.node))),
                    )
                    .into_any_element()
            }
            Col::Size => div()
                .w_full()
                .text_right()
                .child(format::bytes(node.size))
                .into_any_element(),
            Col::Share => {
                let share = tree.share_of_parent(row.node);
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .w(px(56.))
                            .h(px(8.))
                            .flex_shrink_0()
                            .rounded_sm()
                            .bg(theme.muted)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_sm()
                                    .bg(theme.primary)
                                    .w(relative(share as f32)),
                            ),
                    )
                    .child(div().text_color(muted).child(format::percent(share)))
                    .into_any_element()
            }
            Col::Files | Col::Dirs => {
                let value = if COLUMNS[col_ix] == Col::Files { node.files } else { node.dirs };
                div()
                    .w_full()
                    .text_right()
                    .text_color(muted)
                    .when(node.is_dir(), |this| this.child(format::count(value)))
                    .into_any_element()
            }
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.text(row_ix, col_ix).into())
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        self.text(row_ix, col_ix)
    }
}

impl TreeDelegate {
    /// Plain text of a cell, for screen readers and export.
    fn text(&self, row_ix: usize, col_ix: usize) -> String {
        let (Some(tree), Some(row)) = (&self.tree, self.rows.get(row_ix)) else {
            return String::new();
        };
        let node = tree.node(row.node);
        match COLUMNS[col_ix] {
            Col::Name => tree.name(row.node).to_string(),
            Col::Size => format::bytes(node.size),
            Col::Share => format::percent(tree.share_of_parent(row.node)),
            Col::Files if node.is_dir() => format::count(node.files),
            Col::Dirs if node.is_dir() => format::count(node.dirs),
            Col::Files | Col::Dirs => String::new(),
        }
    }
}
