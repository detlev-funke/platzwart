//! What an archive holds, in the preview: a table like the Files panel's –
//! name, folder, type, size. A click on a title sorts by it (again: the
//! other way round), a column's border drags it wider and a double-click
//! on the border fits it to its content. A right-click on a title opens
//! the column's value filter (see `value_filter`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_archive::Contents;
use platzwart_core::format;

use crate::column_fit::{Measure, widest};
use crate::value_filter::{self, Chosen, Popup};

/// The columns, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// What each column's value filter compares, in the columns' order.
    values: [String; 4],
}

impl Row {
    fn value(&self, col: Col) -> &str {
        &self.values[col as usize]
    }

    /// Whether it has one of the values chosen for each column filtered.
    fn passes(&self, filters: &HashMap<Col, HashSet<String>>) -> bool {
        filters.iter().all(|(&col, chosen)| chosen.contains(self.value(col)))
    }
}

#[derive(Default)]
pub struct ArchiveTable {
    /// What is shown (the panel holds it too: compared to know it is shown).
    contents: Option<Rc<Contents>>,
    /// Shared with the thread that counts a column's values.
    rows: Arc<Vec<Row>>,
    /// Indexes into `rows`, in the order shown – those the filters let through.
    order: Vec<usize>,
    /// Sorted by this column, and whether the other way round.
    sort: Option<(Col, bool)>,
    /// The values each filtered column is narrowed to.
    filters: HashMap<Col, HashSet<String>>,
    /// The value filter open, if any.
    popup: Option<Popup<Col>>,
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

    /// Shows `contents`, sorted by folder and unfiltered, as an archive
    /// starts.
    pub fn set_contents(&mut self, contents: Rc<Contents>) {
        let rows = contents
            .entries
            .iter()
            .map(|e| {
                let path = e.path.trim_end_matches('/');
                let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
                let kind = if e.is_dir { tr!("Folder").to_string() } else { kind_of(path).to_uppercase() };
                let size = if e.is_dir { String::new() } else { format::bytes(e.size) };
                // Names by their first letter, sizes in ranges: values
                // worth choosing from.
                let values = [
                    value_filter::first_letter(name),
                    value_filter::or_dash(folder),
                    value_filter::or_dash(kind.as_str()),
                    if e.is_dir { value_filter::or_dash("") } else { value_filter::size_bucket(e.size) },
                ];
                Row {
                    name: name.to_string().into(),
                    folder: folder.to_string().into(),
                    kind: kind.into(),
                    size: size.into(),
                    bytes: e.size,
                    is_dir: e.is_dir,
                    path: path.to_lowercase(),
                    values,
                }
            })
            .collect();
        self.rows = Arc::new(rows);
        self.contents = Some(contents);
        self.sort = Some((Col::Folder, false));
        self.filters.clear();
        self.popup = None;
        self.sort_rows();
    }

    /// How many entries the filters let through, of how many (`None`:
    /// not filtered).
    pub fn filtered(&self) -> Option<(usize, usize)> {
        (!self.filters.is_empty()).then(|| (self.order.len(), self.rows.len()))
    }

    /// Whether a column's value filter is open (it has the keys then).
    pub fn filter_open(&self) -> bool {
        self.popup.is_some()
    }

    /// The value filter open, if any (tests).
    #[cfg(test)]
    pub fn popup(&self) -> Option<&Popup<Col>> {
        self.popup.as_ref()
    }

    fn set_filter(&mut self, col: Col, chosen: Chosen) {
        match chosen {
            Some(chosen) => self.filters.insert(col, chosen),
            None => self.filters.remove(&col),
        };
        self.sort_rows();
    }

    /// The text size its cells were last drawn in (tests).
    #[cfg(test)]
    pub fn text_size(&self, window: &Window) -> Pixels {
        self.measure.text_size(window)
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
        if !self.filters.is_empty() {
            order.retain(|&ix| rows[ix].passes(&self.filters));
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

/// Opens the value filter of `col` at `at`: open at once, the values of
/// the entries the other columns' filters let through counted – on a
/// thread for a long archive.
fn open_filter(table: &mut TableState<ArchiveTable>, col: Col, at: Point<Pixels>, window: &mut Window, cx: &mut Context<TableState<ArchiveTable>>) {
    fn slot(table: &mut TableState<ArchiveTable>) -> &mut Option<Popup<Col>> {
        &mut table.delegate_mut().popup
    }
    let list = table.delegate();
    let chosen = list.filters.get(&col).cloned();
    let rows = list.rows.clone();
    let mut others = list.filters.clone();
    others.remove(&col);
    let apply = |table: &mut TableState<ArchiveTable>, col, chosen, cx: &mut Context<TableState<ArchiveTable>>| {
        table.delegate_mut().set_filter(col, chosen);
        table.refresh(cx);
        cx.notify();
    };
    let mut popup = Popup::open(col, col.title(), chosen, at, slot, apply, window, cx);
    let on_thread = rows.len() >= value_filter::THREAD_FROM;
    let count = move || {
        let passing = rows.iter().filter(|row| row.passes(&others));
        value_filter::count(passing.map(|row| row.value(col).to_string()))
    };
    popup.count(on_thread, count, |counts| counts, cx);
    table.delegate_mut().popup = Some(popup);
    cx.notify();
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

    /// The whole title sorts on click; a right-click opens the column's
    /// value filter. A filtered column shows a funnel.
    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        let filtered = self.filters.contains_key(&col);
        let open = self.popup.as_ref().is_some_and(|popup| popup.key == col);
        let primary = cx.theme().primary;
        h_flex()
            .id(("archive-head", col_ix))
            .debug_selector(move || format!("archive-head-{col_ix}"))
            .size_full()
            .gap_1()
            .cursor_pointer()
            .when(col == Col::Size, |this| this.justify_end())
            .when(open, |this| this.text_color(primary))
            .child(col.title())
            .when(filtered, |this| this.child(Icon::new(IconName::Funnel).xsmall().text_color(primary)))
            .on_click(cx.listener(move |table, _: &ClickEvent, _, cx| {
                table.delegate_mut().sort_by(col);
                table.refresh(cx);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    open_filter(table, col, event.position, window, cx);
                }),
            )
    }

    /// The value filter open, over everything.
    fn render_header(&mut self, _: &mut Window, _: &mut Context<TableState<Self>>) -> Stateful<Div> {
        div().id("header").children(self.popup.as_ref().map(|popup| popup.render()))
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

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::component::table::{DataTable, TableState};
    use gpui_kit::{
        AppContext as _, Context, Entity, Focusable as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Render, Styled as _,
        TestAppContext, VisualTestContext, Window, div, point, px, size,
    };
    use platzwart_archive::{ArchiveEntry, Contents};

    use super::{ArchiveTable, Col, open_filter};
    use crate::value_filter::{self, ValueFilter};

    struct Host(Entity<TableState<ArchiveTable>>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(DataTable::new(&self.0))
        }
    }

    fn entry(path: &str, size: u64) -> ArchiveEntry {
        ArchiveEntry { path: path.to_string(), size, is_dir: path.ends_with('/'), encrypted: false }
    }

    /// An archive's table with `entries`, in a window never shown.
    fn table_window(cx: &mut TestAppContext, entries: Vec<ArchiveEntry>) -> (Entity<TableState<ArchiveTable>>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let contents = Rc::new(Contents { entries, truncated: false, lock: None });
        let (host, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(ArchiveTable::default(), window, cx));
            table.update(cx, |t, cx| {
                t.delegate_mut().set_contents(contents);
                t.refresh(cx);
            });
            Host(table)
        });
        cx.simulate_resize(size(px(900.), px(500.)));
        cx.run_until_parked();
        let table = host.read_with(cx, |h, _| h.0.clone());
        (table, cx)
    }

    fn sample() -> Vec<ArchiveEntry> {
        vec![
            entry("docs/", 0),
            entry("docs/anleitung.txt", 10),
            entry("docs/brief.pdf", 5000),
            entry("bilder/foto.png", 2_000_000),
            entry("liesmich.txt", 10),
        ]
    }

    fn paths(table: &Entity<TableState<ArchiveTable>>, cx: &mut VisualTestContext) -> Vec<String> {
        table.read_with(cx, |t, _| t.delegate().paths())
    }

    fn popup_filter(table: &Entity<TableState<ArchiveTable>>, cx: &mut VisualTestContext) -> Option<Entity<ValueFilter>> {
        table.read_with(cx, |t, _| t.delegate().popup().map(|p| p.filter().clone()))
    }

    fn right_click(cx: &mut VisualTestContext, col_ix: usize) {
        let head = cx.debug_bounds(format!("archive-head-{col_ix}").leak()).expect("the column's title");
        cx.simulate_mouse_down(head.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(head.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    }

    fn click(cx: &mut VisualTestContext, selector: &str) {
        let bounds = cx.debug_bounds(selector.to_string().leak()).unwrap_or_else(|| panic!("{selector} drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    /// A right-click on a title opens the column's value filter: the types
    /// with how many entries have each. Each type checked narrows the table
    /// at once, several at once; the other columns count only what is left.
    /// Closed, the filter stays and is checked when opened again; "Show
    /// all" lifts it, and another archive starts unfiltered.
    #[gpui_kit::test]
    fn the_value_filter_filters_live(cx: &mut TestAppContext) {
        let (table, cx) = table_window(cx, sample());
        right_click(cx, 2);
        let filter = popup_filter(&table, cx).expect("open");
        let folder = tr!("Folder").to_string();
        let shown = filter.read_with(cx, |f, cx| f.shown(cx));
        let mut expected = vec![("TXT".to_string(), 2), (folder, 1), ("PDF".to_string(), 1), ("PNG".to_string(), 1)];
        expected[1..].sort();
        assert_eq!(shown, expected);

        let row_of = |cx: &mut VisualTestContext, value: &str| {
            let shown = filter.read_with(cx, |f, cx| f.shown(cx));
            shown.iter().position(|(v, _)| v == value).unwrap()
        };
        let txt = row_of(cx, "TXT");
        click(cx, &format!("value-filter-row-{txt}"));
        assert_eq!(paths(&table, cx), ["docs/anleitung.txt", "liesmich.txt"], "live");
        let pdf = row_of(cx, "PDF");
        click(cx, &format!("value-filter-row-{pdf}"));
        assert_eq!(paths(&table, cx), ["docs/anleitung.txt", "docs/brief.pdf", "liesmich.txt"], "two types");
        click(cx, &format!("value-filter-row-{txt}"));
        assert_eq!(paths(&table, cx), ["docs/brief.pdf"], "unchecked: gone again");
        assert_eq!(table.read_with(cx, |t, _| t.delegate().filtered()), Some((1, 5)));

        cx.simulate_keystrokes("escape");
        assert!(popup_filter(&table, cx).is_none(), "closed");
        let focused = cx.update(|window, cx| table.read(cx).focus_handle(cx).is_focused(window));
        assert!(focused, "the keys back with the table");
        assert_eq!(paths(&table, cx), ["docs/brief.pdf"], "the filter stays");

        // The folders: only what the type filter leaves.
        right_click(cx, 1);
        let filter = popup_filter(&table, cx).expect("open");
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [("docs".to_string(), 1)]);
        cx.simulate_keystrokes("escape");

        right_click(cx, 2);
        let filter = popup_filter(&table, cx).expect("open again");
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), ["PDF"], "checked as left");
        click(cx, "value-filter-show-all");
        assert_eq!(paths(&table, cx).len(), 5);
        assert_eq!(table.read_with(cx, |t, _| t.delegate().filtered()), None);

        // Another archive: unfiltered, the filter closed.
        click(cx, "value-filter-row-0");
        assert_eq!(paths(&table, cx).len(), 2);
        table.update(cx, |t, cx| {
            t.delegate_mut().set_contents(Rc::new(Contents { entries: sample(), truncated: false, lock: None }));
            t.refresh(cx);
        });
        assert_eq!(paths(&table, cx).len(), 5);
        assert!(popup_filter(&table, cx).is_none());
    }

    /// Names are offered by their first letter, sizes in ranges, entries
    /// in no folder as "–".
    #[gpui_kit::test]
    fn names_sizes_and_the_top_folder_as_values(cx: &mut TestAppContext) {
        let (table, cx) = table_window(cx, sample());
        let values = |cx: &mut VisualTestContext, col: Col| {
            table.update_in(cx, |t, window, cx| open_filter(t, col, point(px(40.), px(10.)), window, cx));
            let filter = popup_filter(&table, cx).expect("open");
            let mut values: Vec<String> = filter.read_with(cx, |f, cx| f.shown(cx)).into_iter().map(|(v, _)| v).collect();
            values.sort();
            values
        };
        assert_eq!(values(cx, Col::Name), ["A", "B", "D", "F", "L"]);
        assert_eq!(values(cx, Col::Folder), ["bilder", "docs", "–"]);
        let mut sizes =
            vec!["–".to_string(), value_filter::size_bucket(10), value_filter::size_bucket(5000), value_filter::size_bucket(2_000_000)];
        sizes.sort();
        assert_eq!(values(cx, Col::Size), sizes);
    }

    /// A long archive's values are counted on a thread ("Loading …"
    /// meanwhile), a short one's right away.
    #[gpui_kit::test]
    fn a_long_archive_is_counted_on_a_thread(cx: &mut TestAppContext) {
        let many = (0..value_filter::THREAD_FROM).map(|n| entry(&format!("teil{n}.dat"), 10)).collect();
        let (table, cx) = table_window(cx, many);
        let open = |cx: &mut VisualTestContext| {
            table.update_in(cx, |t, window, cx| open_filter(t, Col::Type, point(px(40.), px(10.)), window, cx));
            popup_filter(&table, cx).expect("open at once")
        };
        let filter = open(cx);
        assert!(filter.read_with(cx, |f, cx| f.is_counting(cx)), "counting on a thread");
        cx.run_until_parked();
        assert!(!filter.read_with(cx, |f, cx| f.is_counting(cx)));
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [("DAT".to_string(), value_filter::THREAD_FROM)]);

        table.update(cx, |t, cx| {
            t.delegate_mut().set_contents(Rc::new(Contents { entries: sample(), truncated: false, lock: None }));
            t.refresh(cx);
        });
        let filter = open(cx);
        assert!(!filter.read_with(cx, |f, cx| f.is_counting(cx)), "a short archive: counted right away");
    }
}
