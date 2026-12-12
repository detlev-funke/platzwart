//! Before "Extract here" puts files where files of the same name are
//! already: a dialog lists them – each one's name, size and date as in the
//! archive, how what is there compares, the folder it goes to, the archive
//! – and asks what to do: skip them all, replace them all, keep both (what
//! comes out of the archive gets a free name with a number), or replace
//! only those checked. "Cancel" extracts nothing.
//!
//! The table is like the others: a click on a title sorts by it (again:
//! the other way round), a right-click opens the column's value filter
//! (see `value_filter`), a border drags the column wider and a double-click
//! on one fits it. The box in the first title checks or clears all rows
//! shown; "Replace checked" replaces those checked that are shown.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_archive::{Conflict, OnConflict};
use platzwart_core::format;

use crate::column_fit::{Measure, widest};
use crate::dialog_choices::{Choice, Choices, Kind, WithChoices as _};
use crate::model::DateGroup;
use crate::value_filter::{self, Chosen, Popup};

/// What to do with each file in the way: by the archive it comes from and
/// where it goes.
pub type Decisions = HashMap<(PathBuf, PathBuf), OnConflict>;

/// The columns, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Col {
    /// The box: replace it.
    Check,
    Name,
    Size,
    Date,
    /// How what is there compares.
    There,
    /// The folder it goes to.
    Target,
    Archive,
}

const COLUMNS: [Col; 7] = [Col::Check, Col::Name, Col::Size, Col::Date, Col::There, Col::Target, Col::Archive];

impl Col {
    fn title(self) -> &'static str {
        match self {
            Col::Check => "",
            Col::Name => tr!("Name"),
            Col::Size => tr!("Size"),
            Col::Date => tr!("Date modified"),
            Col::There => tr!("What is there"),
            Col::Target => tr!("Target"),
            Col::Archive => tr!("Archive"),
        }
    }
}

/// A file in the way, as its row shows it.
struct Row {
    archive: PathBuf,
    target: PathBuf,
    name: SharedString,
    size: SharedString,
    bytes: u64,
    date: SharedString,
    /// As the archive says (seconds since 1970; 0: unknown).
    modified: i64,
    there: SharedString,
    /// How what is there compares, in sorting order: older, the same,
    /// newer, unknown, a folder.
    rank: u8,
    folder: SharedString,
    archive_name: SharedString,
    /// A folder is in the way: it stays, there is no box to check.
    blocked: bool,
    /// What each column's value filter compares, in the columns' order.
    values: [String; 7],
}

fn seconds(time: Option<SystemTime>) -> i64 {
    time.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

impl Row {
    fn new(archive: &Path, conflict: &Conflict, today: chrono::NaiveDate) -> Self {
        let name = name_of(&conflict.target);
        let folder = conflict.target.parent().map(|p| p.display().to_string()).unwrap_or_default();
        let archive_name = name_of(archive);
        let modified = seconds(conflict.modified);
        let existing = seconds(conflict.existing_modified);
        // ZIP keeps times to two seconds.
        let (relation, rank) = if conflict.existing_is_dir {
            (tr!("A folder (stays)"), 4)
        } else if modified == 0 || existing == 0 {
            ("–", 3)
        } else if (existing - modified).abs() <= 2 {
            (tr!("Same date"), 1)
        } else if existing < modified {
            (tr!("Older"), 0)
        } else {
            (tr!("Newer"), 2)
        };
        let there = if conflict.existing_is_dir { relation.to_string() } else { format!("{relation} · {}", format::bytes(conflict.existing_size)) };
        let values = [
            String::new(),
            value_filter::first_letter(&name),
            value_filter::size_bucket(conflict.size),
            DateGroup::of(modified, today).label().to_string(),
            relation.to_string(),
            value_filter::or_dash(folder.as_str()),
            archive_name.clone(),
        ];
        Row {
            archive: archive.to_path_buf(),
            target: conflict.target.clone(),
            name: name.into(),
            size: format::bytes(conflict.size).into(),
            bytes: conflict.size,
            date: crate::model::format_date(modified).into(),
            modified,
            there: there.into(),
            rank,
            folder: folder.into(),
            archive_name: archive_name.into(),
            blocked: conflict.existing_is_dir,
            values,
        }
    }

    fn value(&self, col: Col) -> &str {
        &self.values[col as usize]
    }

    /// Whether it has one of the values chosen for each column filtered.
    fn passes(&self, filters: &HashMap<Col, HashSet<String>>) -> bool {
        filters.iter().all(|(&col, chosen)| chosen.contains(self.value(col)))
    }

    fn key(&self) -> (PathBuf, PathBuf) {
        (self.archive.clone(), self.target.clone())
    }
}

/// The files in the way, as a table.
pub struct ConflictTable {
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
    measure: Measure,
    /// The rows checked (indexes into `rows`): to be replaced.
    checked: HashSet<usize>,
}

impl ConflictTable {
    /// The files in the way – each with the archive it comes from –, sorted
    /// by where they go, none checked.
    pub fn new(conflicts: &[(PathBuf, Conflict)]) -> Self {
        let today = chrono::Local::now().date_naive();
        let rows = conflicts.iter().map(|(archive, conflict)| Row::new(archive, conflict, today)).collect();
        let mut table = ConflictTable {
            rows: Arc::new(rows),
            order: Vec::new(),
            sort: Some((Col::Target, false)),
            filters: HashMap::new(),
            popup: None,
            measure: Measure::default(),
            checked: HashSet::new(),
        };
        table.sort_rows();
        table
    }

    /// Each file comes to `choice`.
    pub fn all(&self, choice: OnConflict) -> Decisions {
        self.rows.iter().map(|row| (row.key(), choice)).collect()
    }

    /// The rows checked and shown are replaced, the others skipped.
    pub fn as_checked(&self) -> Decisions {
        let shown: HashSet<usize> = self.order.iter().copied().collect();
        let replaced = |ix: &usize| self.checked.contains(ix) && shown.contains(ix);
        self.rows.iter().enumerate().map(|(ix, row)| (row.key(), if replaced(&ix) { OnConflict::Replace } else { OnConflict::Skip })).collect()
    }

    /// How many rows shown are checked, of how many shown.
    pub fn checked_shown(&self) -> (usize, usize) {
        (self.order.iter().filter(|ix| self.checked.contains(ix)).count(), self.order.len())
    }

    fn set_checked(&mut self, ix: usize, on: bool) {
        if self.rows.get(ix).is_none_or(|row| row.blocked) {
            return;
        }
        if on {
            self.checked.insert(ix);
        } else {
            self.checked.remove(&ix);
        }
    }

    /// Whether every row shown that can be checked is.
    fn all_shown_checked(&self) -> bool {
        let mut can = self.order.iter().filter(|&&ix| !self.rows[ix].blocked).peekable();
        can.peek().is_some() && can.all(|ix| self.checked.contains(ix))
    }

    /// Checks (or clears) all rows shown.
    fn check_shown(&mut self, on: bool) {
        for ix in self.order.clone() {
            self.set_checked(ix, on);
        }
    }

    /// The text size its cells were last drawn in (tests).
    #[cfg(test)]
    pub fn text_size(&self, window: &Window) -> Pixels {
        self.measure.text_size(window)
    }

    /// The names in the order shown (tests).
    #[cfg(test)]
    pub fn names(&self) -> Vec<String> {
        self.order.iter().map(|&ix| self.rows[ix].name.to_string()).collect()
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

    /// A click on a title: sorted by it, again the other way round. Sizes
    /// and dates read best largest and newest first.
    fn sort_by(&mut self, col: Col) {
        self.sort = Some(match self.sort {
            Some((sorted, descending)) if sorted == col => (col, !descending),
            _ => (col, matches!(col, Col::Size | Col::Date)),
        });
        self.sort_rows();
    }

    fn sort_rows(&mut self) {
        let rows = &self.rows;
        let mut order: Vec<usize> = (0..rows.len()).collect();
        let (col, descending) = self.sort.unwrap_or((Col::Target, false));
        let by_place = |a: &Row, b: &Row| a.target.cmp(&b.target).then(a.archive.cmp(&b.archive));
        let cmp = |a: &Row, b: &Row| -> Ordering {
            match col {
                Col::Check | Col::Target => by_place(a, b),
                Col::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(by_place(a, b)),
                Col::Size => a.bytes.cmp(&b.bytes).then(by_place(a, b)),
                Col::Date => a.modified.cmp(&b.modified).then(by_place(a, b)),
                Col::There => a.rank.cmp(&b.rank).then(by_place(a, b)),
                Col::Archive => a.archive_name.to_lowercase().cmp(&b.archive_name.to_lowercase()).then(by_place(a, b)),
            }
        };
        order.sort_by(|&a, &b| cmp(&rows[a], &rows[b]));
        if descending {
            order.reverse();
        }
        if !self.filters.is_empty() {
            order.retain(|&ix| rows[ix].passes(&self.filters));
        }
        self.order = order;
    }

    fn row(&self, row_ix: usize) -> Option<(usize, &Row)> {
        self.order.get(row_ix).and_then(|&ix| self.rows.get(ix).map(|row| (ix, row)))
    }

    fn text(row: &Row, col: Col) -> SharedString {
        match col {
            Col::Check => SharedString::default(),
            Col::Name => row.name.clone(),
            Col::Size => row.size.clone(),
            Col::Date => row.date.clone(),
            Col::There => row.there.clone(),
            Col::Target => row.folder.clone(),
            Col::Archive => row.archive_name.clone(),
        }
    }
}

/// Opens the value filter of `col` at `at`, the values of the rows the
/// other columns' filters let through counted.
fn open_filter(table: &mut TableState<ConflictTable>, col: Col, at: Point<Pixels>, window: &mut Window, cx: &mut Context<TableState<ConflictTable>>) {
    fn slot(table: &mut TableState<ConflictTable>) -> &mut Option<Popup<Col>> {
        &mut table.delegate_mut().popup
    }
    let list = table.delegate();
    let chosen = list.filters.get(&col).cloned();
    let rows = list.rows.clone();
    let mut others = list.filters.clone();
    others.remove(&col);
    let apply = |table: &mut TableState<ConflictTable>, col, chosen, cx: &mut Context<TableState<ConflictTable>>| {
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

impl TableDelegate for ConflictTable {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.order.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        let (key, width) = match col {
            Col::Check => ("check", 36.),
            Col::Name => ("name", 190.),
            Col::Size => ("size", 80.),
            Col::Date => ("date", 130.),
            Col::There => ("there", 150.),
            Col::Target => ("target", 220.),
            Col::Archive => ("archive", 130.),
        };
        let mut column = Column::new(key, col.title()).width(px(width));
        match col {
            // Always in view, ahead of the others: when the table scrolls
            // sideways, it stays.
            Col::Check => return column.fixed_left().resizable(false).movable(false),
            Col::Size => column = column.text_right(),
            _ => {}
        }
        // Only the sorted column shows an arrow.
        match self.sort {
            Some((sorted, false)) if sorted == col => column.ascending(),
            Some((sorted, true)) if sorted == col => column.descending(),
            _ => column,
        }
    }

    /// The box checks or clears all rows shown. Any other title sorts on
    /// click; a right-click opens the column's value filter. A filtered
    /// column shows a funnel.
    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        if col == Col::Check {
            let all = self.all_shown_checked();
            return div()
                .debug_selector(|| "conflict-check-all".into())
                .child(
                    Checkbox::new("conflict-check-all")
                        .checked(all)
                        .tooltip(if all { tr!("Clear all shown") } else { tr!("Check all shown") })
                        .on_click(cx.listener(|table, checked: &bool, _, cx| {
                            table.delegate_mut().check_shown(*checked);
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        let filtered = self.filters.contains_key(&col);
        let open = self.popup.as_ref().is_some_and(|popup| popup.key == col);
        let primary = cx.theme().primary;
        h_flex()
            .id(("conflict-head", col_ix))
            .debug_selector(move || format!("conflict-head-{col_ix}"))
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
            .into_any_element()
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
            .id(("conflict-row", row_ix))
            .debug_selector(move || format!("conflict-row-{row_ix}"))
            .when(!crate::lines::enabled(cx), |row| row.border_color(transparent_black()))
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        if col_ix == 1 {
            self.measure.remember(window);
        }
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        let Some((ix, row)) = self.row(row_ix) else { return div().into_any_element() };
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let text = Self::text(row, col);
        let cell = div()
            .debug_selector(move || format!("conflict-cell-{row_ix}-{col_ix}"))
            .w_full()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap();
        match col {
            Col::Check => div()
                .debug_selector(move || format!("conflict-check-{row_ix}"))
                .child(
                    Checkbox::new(("conflict-check", row_ix))
                        .checked(self.checked.contains(&ix))
                        .disabled(row.blocked)
                        .on_click(cx.listener(move |table, checked: &bool, _, cx| {
                            table.delegate_mut().set_checked(ix, *checked);
                            cx.notify();
                        })),
                )
                .into_any_element(),
            Col::Name => h_flex()
                .debug_selector(move || format!("conflict-cell-{row_ix}-{col_ix}"))
                .w_full()
                .gap_1p5()
                .child(Icon::new(IconName::File).xsmall().text_color(muted))
                .child(div().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(fg).child(text))
                .into_any_element(),
            Col::Size => cell.text_right().text_color(muted).child(text).into_any_element(),
            Col::There if row.blocked => cell.text_color(theme.warning).child(text).into_any_element(),
            Col::Date | Col::There | Col::Target | Col::Archive => cell.text_color(muted).child(text).into_any_element(),
        }
    }

    /// Double-click on the border after a title: as wide as the widest of
    /// the column's cells and its title, as drawn.
    fn fit_column(&mut self, col_ix: usize, window: &mut Window, _: &mut Context<TableState<Self>>) -> Option<Pixels> {
        let col = COLUMNS[col_ix.min(COLUMNS.len() - 1)];
        if col == Col::Check {
            return None;
        }
        let measure = &self.measure;
        let cells = self.rows.iter().map(|row| {
            let text = measure.text(&Self::text(row, col), window);
            match col {
                // The icon (0.75 rem) and the gap after it.
                Col::Name => measure.rems(0.75 + 0.375, window) + text,
                _ => text,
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
        let (ix, row) = self.row(row_ix)?;
        Some(match col {
            Col::Check if self.checked.contains(&ix) => tr!("Replace").into(),
            Col::Check => tr!("Skip").into(),
            _ => Self::text(row, col),
        })
    }
}

#[cfg(test)]
thread_local! {
    /// The table of the dialog opened last (tests).
    static SHOWN: std::cell::RefCell<Option<Entity<TableState<ConflictTable>>>> = const { std::cell::RefCell::new(None) };
}

/// The table of the dialog opened last (tests).
#[cfg(test)]
pub fn shown() -> Option<Entity<TableState<ConflictTable>>> {
    SHOWN.with_borrow(Clone::clone)
}

/// Asks what to do with the files in the way – `conflicts`, each with the
/// archive it comes from. `go` gets the answer; on "Cancel" (or Esc) it is
/// not called.
pub fn ask(conflicts: &[(PathBuf, Conflict)], window: &mut Window, cx: &mut App, go: impl Fn(Decisions, &mut Window, &mut App) + 'static) {
    let count = conflicts.len();
    let table = cx.new(|cx| TableState::new(ConflictTable::new(conflicts), window, cx));
    table.update(cx, |table, cx| table.refresh(cx));
    #[cfg(test)]
    SHOWN.with_borrow_mut(|shown| *shown = Some(table.clone()));
    let go = Rc::new(go);
    let with = |decide: fn(&ConflictTable) -> Decisions| {
        let (table, go) = (table.clone(), go.clone());
        move |window: &mut Window, cx: &mut App| {
            let decisions = decide(table.read(cx).delegate());
            go(decisions, window, cx);
        }
    };
    let choices = Choices::new(
        vec![
            Choice::cancel(tr!("Cancel")).apart(),
            Choice::new(tr!("Keep both"), Kind::Plain, with(|t| t.all(OnConflict::KeepBoth)))
                .tooltip(tr!("What comes out of the archive gets a free name with a number")),
            Choice::new(tr!("Replace checked"), Kind::Danger, with(ConflictTable::as_checked))
                .tooltip(tr!("The rows checked and shown are replaced, the others skipped")),
            Choice::new(tr!("Replace all"), Kind::Danger, with(|t| t.all(OnConflict::Replace))),
            Choice::new(tr!("Skip all"), Kind::Plain, with(|t| t.all(OnConflict::Skip))),
        ],
        4,
        cx,
    );
    let title: SharedString = trn!(count, "{n} file is there already", "{n} files are there already").into();
    let buttons = choices.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let (checked, shown) = table.read(cx).delegate().checked_shown();
        dialog
            .title(title.clone())
            .w(px(940.))
            // A click beside it (out of a value filter, say) does not answer.
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_2()
                    .text_sm()
                    .child(tr!(
                        "Extracting puts these files where files of the same name are. What is replaced is gone for good – undo takes back only what is new."
                    ))
                    .child(crate::tables::table(&table, cx).h(px(320.)).w_full().border_1().border_color(border).rounded_md().overflow_hidden())
                    .child(
                        div()
                            .debug_selector(|| "conflicts-checked".into())
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("{checked} of {shown} shown checked", checked = checked, shown = shown)),
                    ),
            )
            .choices(&buttons, window, cx)
    });
    choices.focus_main(window, cx);
}
