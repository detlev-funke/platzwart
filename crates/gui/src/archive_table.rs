//! What an archive holds, in the preview: a table like the Files panel's –
//! name, folder, type, size. A click on a title sorts by it (again: the
//! other way round), a column's border drags it wider and a double-click
//! on the border fits it to its content.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_archive::Contents;
use platzwart_core::format;

use crate::column_fit::{Measure, widest};

/// The columns, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Col {
    Name,
    Folder,
    Type,
    Size,
}

const COLUMNS: [Col; 4] = [Col::Name, Col::Folder, Col::Type, Col::Size];

impl Col {
    fn title(self) -> &'static str {
        match self {
            Col::Name => tr!("Name"),
            Col::Folder => tr!("Folder"),
            Col::Type => tr!("Type"),
            Col::Size => tr!("Size"),
        }
    }
}

/// An entry as its row shows it.
struct Row {
    name: SharedString,
    folder: SharedString,
    kind: SharedString,
    size: SharedString,
    bytes: u64,
    is_dir: bool,
    /// Its whole path, lower case: how it sorts by folder.
    path: String,
}

#[derive(Default)]
pub struct ArchiveTable {
    /// What is shown (the panel holds it too: compared to know it is shown).
    contents: Option<Rc<Contents>>,
    rows: Vec<Row>,
    /// Indexes into `rows`, in the order shown.
    order: Vec<usize>,
    /// Sorted by this column, and whether the other way round.
    sort: Option<(Col, bool)>,
    /// What the column borders were dragged to (empty: as they start); they
    /// stay for the next archive.
    pub widths: Vec<Pixels>,
    measure: Measure,
}

impl ArchiveTable {
    /// Whether it shows these contents.
    pub fn shows(&self, contents: &Rc<Contents>) -> bool {
        self.contents.as_ref().is_some_and(|shown| Rc::ptr_eq(shown, contents))
    }

    /// Shows `contents`, sorted by folder, as an archive starts.
    pub fn set_contents(&mut self, contents: Rc<Contents>) {
        self.rows = contents
            .entries
            .iter()
            .map(|e| {
                let path = e.path.trim_end_matches('/');
                let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
                let kind = if e.is_dir { tr!("Folder").to_string() } else { kind_of(path).to_uppercase() };
                let size = if e.is_dir { String::new() } else { format::bytes(e.size) };
                Row {
                    name: name.to_string().into(),
                    folder: folder.to_string().into(),
                    kind: kind.into(),
                    size: size.into(),
                    bytes: e.size,
                    is_dir: e.is_dir,
                    path: path.to_lowercase(),
                }
            })
            .collect();
        self.contents = Some(contents);
        self.sort = Some((Col::Folder, false));
        self.sort_rows();
    }

    /// The entries' paths in the order shown.
    #[cfg(test)]
    pub fn paths(&self) -> Vec<String> {
        let entries = self.contents.as_ref().map(|c| &c.entries);
        self.order.iter().filter_map(|&ix| entries.map(|e| e[ix].path.clone())).collect()
    }

    /// A click on a title: sorted by it, again the other way round. Sizes
    /// read best largest first.
    fn sort_by(&mut self, col: Col) {
        self.sort = Some(match self.sort {
            Some((sorted, descending)) if sorted == col => (col, !descending),
            _ => (col, col == Col::Size),
        });
        self.sort_rows();
    }

    fn sort_rows(&mut self) {
        let rows = &self.rows;
        let mut order: Vec<usize> = (0..rows.len()).collect();
        let (col, descending) = self.sort.unwrap_or((Col::Folder, false));
        match col {
            Col::Name => order.sort_by_cached_key(|&ix| (rows[ix].name.to_lowercase(), rows[ix].path.clone())),
            Col::Folder => order.sort_by(|&a, &b| rows[a].path.cmp(&rows[b].path)),
            Col::Type => order.sort_by_cached_key(|&ix| (!rows[ix].is_dir, rows[ix].kind.to_lowercase(), rows[ix].path.clone())),
            Col::Size => order.sort_by_key(|&ix| (rows[ix].bytes, rows[ix].is_dir)),
        }
        if descending {
            order.reverse();
        }
        self.order = order;
    }

    fn row(&self, row_ix: usize) -> Option<&Row> {
        self.order.get(row_ix).and_then(|&ix| self.rows.get(ix))
    }

    fn text(row: &Row, col: Col) -> &SharedString {
        match col {
            Col::Name => &row.name,
            Col::Folder => &row.folder,
            Col::Type => &row.kind,
            Col::Size => &row.size,
        }
    }
}

/// An entry's ending, as its type.
pub fn kind_of(path: &str) -> String {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map(|(_, ext)| ext.to_lowercase()).unwrap_or_default()
}

impl TableDelegate for ArchiveTable {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.order.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        let (key, width) = match col {
            Col::Name => ("name", 220.),
            Col::Folder => ("folder", 180.),
            Col::Type => ("type", 70.),
            Col::Size => ("size", 85.),
        };
        let width = self.widths.get(col_ix).copied().unwrap_or(px(width));
        let mut column = Column::new(key, col.title()).width(width);
        if col == Col::Size {
            column = column.text_right();
        }
        // Only the sorted column shows an arrow.
        match self.sort {
            Some((sorted, false)) if sorted == col => column.ascending(),
            Some((sorted, true)) if sorted == col => column.descending(),
            _ => column,
        }
    }

    /// The whole title sorts on click.
    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        h_flex()
            .id(("archive-head", col_ix))
            .debug_selector(move || format!("archive-head-{col_ix}"))
            .size_full()
            .cursor_pointer()
            .when(col == Col::Size, |this| this.justify_end())
            .child(col.title())
            .on_click(cx.listener(move |table, _: &ClickEvent, _, cx| {
                table.delegate_mut().sort_by(col);
                table.refresh(cx);
                cx.notify();
            }))
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        self.sort = match sort {
            ColumnSort::Default => None,
            ColumnSort::Ascending => Some((col, false)),
            ColumnSort::Descending => Some((col, true)),
        };
        self.sort_rows();
        cx.notify();
    }

    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        // Without separator lines the rows draw theirs invisible.
        div()
            .id(("archive-row", row_ix))
            .debug_selector(move || format!("archive-row-{row_ix}"))
            .when(!crate::lines::enabled(cx), |row| row.border_color(transparent_black()))
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        if col_ix == 0 {
            self.measure.remember(window);
        }
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        let Some(row) = self.row(row_ix) else { return div().into_any_element() };
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let text = Self::text(row, col).clone();
        let cell = div()
            .debug_selector(move || format!("archive-cell-{row_ix}-{col_ix}"))
            .w_full()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap();
        match col {
            Col::Name => h_flex()
                .debug_selector(move || format!("archive-cell-{row_ix}-{col_ix}"))
                .w_full()
                .gap_1p5()
                .child(Icon::new(if row.is_dir { IconName::Folder } else { IconName::File }).xsmall().text_color(muted))
                .child(
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(if row.is_dir { muted } else { fg })
                        .child(text),
                )
                .into_any_element(),
            Col::Size => cell.text_right().text_color(muted).child(text).into_any_element(),
            Col::Folder | Col::Type => cell.text_color(muted).child(text).into_any_element(),
        }
    }

    /// Double-click on the border after a title: as wide as the widest of
    /// the column's cells and its title, as drawn.
    fn fit_column(&mut self, col_ix: usize, window: &mut Window, _: &mut Context<TableState<Self>>) -> Option<Pixels> {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        let measure = &self.measure;
        let cells = self.rows.iter().map(|row| {
            let text = measure.text(Self::text(row, col), window);
            match col {
                // The icon (0.75 rem) and the gap after it.
                Col::Name => measure.rems(0.75 + 0.375, window) + text,
                Col::Folder | Col::Type | Col::Size => text,
            }
        });
        let mut title = measure.text(col.title(), window);
        if self.sort.is_some_and(|(sorted, _)| sorted == col) {
            title += measure.sort_arrow(window);
        }
        widest(cells.chain([title]))
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        self.row(row_ix).map(|row| Self::text(row, col).clone())
    }
}
