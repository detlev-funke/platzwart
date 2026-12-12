//! "Changes": the files changed since the panel opened, at most
//! [`LOG_KEPT`] (the one changed longest ago goes for a new one) – of what
//! kind, how big, made and changed when, how often, and which process has
//! it open and how much that process writes. The same table as everywhere
//! (a click on a title sorts, a right-click filters by value, a
//! double-click on a row shows the file in its folder). Above it "Pause"
//! (the table stands still, nothing is counted until resumed), "Reset",
//! the switch for system files and the own filter (exclusions as in the
//! search, remembered apart).
//!
//! Counting starts when the panel opens and ends when it closes (see
//! `Activity::open_log`). Who writes a file is asked on a thread, once a
//! second, for the files changed just now: the processes that have it open
//! (see `platzwart_shell::processes`), and how much each writes per
//! second – in all, to this file and any other: exact where a process
//! writes only the one file. A file written and closed at once is caught
//! only now and then; the process found last stays. What the system
//! writes for a process – through a file mapping, or to a virtual disk of
//! Hyper-V – counts for no process: telling it per file takes the
//! kernel's file events (ETW), which need administrator rights.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Selectable as _, Sizable as _, Size, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::activity::{self, Activity, Entry, Kind, LOG_KEPT};
use platzwart_core::format;
use platzwart_core::search::ExclusionKind;
use platzwart_shell::processes::{self, Process};

use crate::column_fit::{Measure, widest};
use crate::exclusion_editor::{ExclusionEditor, ExclusionEditorEvent};
use crate::value_filter::{self, Chosen, Popup};

dock_panel!(ChangesPanel, "changes", tr!("Changes"));

/// Where the own filter's chips are remembered (apart from the search's).
const OWN_FILE: &str = "aenderungen-ausschluesse.txt";
/// How often the table is brought up to date, and who writes asked.
const EVERY: Duration = Duration::from_secs(1);
/// A file changed within this long counts as being written: its process
/// is asked for, its rate shown.
const FRESH: Duration = Duration::from_secs(5);
/// At most so many files asked for their processes per round (Windows
/// asks file by file).
const ASKED_AT_ONCE: usize = 16;
/// At most so many files asked when they were made per round.
const MADE_AT_ONCE: usize = 100;

pub enum ChangesEvent {
    /// Show this file in its folder.
    ShowFile(PathBuf),
    /// This file was chosen in the table: into the preview and the details.
    Chosen(PathBuf),
}

impl EventEmitter<ChangesEvent> for ChangesPanel {}

/// The columns, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Col {
    Name,
    Folder,
    Kind,
    Size,
    Created,
    Changed,
    Changes,
    Process,
    Rate,
}

const COLUMNS: [Col; 9] = [Col::Name, Col::Folder, Col::Kind, Col::Size, Col::Created, Col::Changed, Col::Changes, Col::Process, Col::Rate];

impl Col {
    fn title(self) -> &'static str {
        match self {
            Col::Name => tr!("Name"),
            Col::Folder => tr!("Folder"),
            Col::Kind => tr!("Change"),
            Col::Size => tr!("Size"),
            Col::Created => tr!("Created"),
            Col::Changed => tr!("Last change"),
            Col::Changes => tr!("Changes"),
            Col::Process => tr!("Process"),
            Col::Rate => tr!("Write rate"),
        }
    }

    /// Numbers and dates: right-aligned, largest first.
    fn is_number(self) -> bool {
        matches!(self, Col::Size | Col::Created | Col::Changed | Col::Changes | Col::Rate)
    }
}

fn kind_text(kind: Kind) -> &'static str {
    match kind {
        Kind::Created => tr!("New"),
        Kind::Modified => tr!("Changed"),
        Kind::Renamed => tr!("Renamed"),
        Kind::Removed => tr!("Deleted"),
    }
}

/// When a file changed or was made: today with the seconds, else the day
/// with the time.
fn when(at: SystemTime) -> String {
    let Ok(since) = at.duration_since(SystemTime::UNIX_EPOCH) else { return String::new() };
    let local = chrono::DateTime::from_timestamp(since.as_secs() as i64, 0).map(|t| t.with_timezone(&chrono::Local));
    match local {
        Some(t) if t.date_naive() == chrono::Local::now().date_naive() => t.format("%H:%M:%S").to_string(),
        Some(_) => crate::model::format_date(since.as_secs() as i64),
        None => String::new(),
    }
}

fn day(at: Option<SystemTime>) -> String {
    let secs = at.and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    value_filter::or_dash(crate::model::format_day(secs))
}

/// Bytes per second as shown.
fn rate_text(rate: f64) -> String {
    format!("{}/s", format::bytes(rate as u64))
}

/// What the threads found out, kept from round to round.
#[derive(Default)]
struct Looked {
    /// The processes last found with the file open.
    holders: HashMap<PathBuf, Vec<Process>>,
    /// When the file was made (`None`: not known, or gone).
    created: HashMap<PathBuf, Option<SystemTime>>,
    /// Per process: what it had written in all when last asked, and when.
    written: HashMap<u32, (Instant, u64)>,
    /// Per process: the bytes per second it writes, as last measured.
    rates: HashMap<u32, f64>,
}

/// What one round on a thread found.
#[derive(Default)]
struct Found {
    holders: Vec<(PathBuf, Vec<Process>)>,
    created: Vec<(PathBuf, Option<SystemTime>)>,
    written: HashMap<u32, (Instant, u64)>,
    rates: HashMap<u32, f64>,
}

/// What a round asks about.
#[derive(Default)]
struct Ask {
    /// Files changed just now: who has them open.
    fresh: Vec<PathBuf>,
    /// Processes found before for files changed just now: what they write.
    known: Vec<u32>,
    /// Files not yet asked when they were made.
    unmade: Vec<PathBuf>,
}

impl Ask {
    fn is_empty(&self) -> bool {
        self.fresh.is_empty() && self.known.is_empty() && self.unmade.is_empty()
    }
}

/// One round (on a thread): the processes that have the files `fresh`
/// open – and of those already known for them – how much each wrote since
/// `written` (what each had written before, and when); when the files
/// `unmade` were made.
fn look(ask: Ask, written: HashMap<u32, (Instant, u64)>) -> Found {
    let Ask { fresh, known, unmade } = ask;
    let created = unmade
        .into_iter()
        .map(|path| {
            let made = std::fs::metadata(&path).ok().and_then(|meta| meta.created().ok());
            (path, made)
        })
        .collect();
    let holders: Vec<(PathBuf, Vec<Process>)> = fresh.iter().cloned().zip(processes::holders(&fresh)).collect();
    let mut pids: Vec<u32> = holders.iter().flat_map(|(_, held)| held.iter().map(|p| p.pid)).chain(known).collect();
    pids.sort_unstable();
    pids.dedup();
    let now = Instant::now();
    let mut found = Found { holders, created, ..Found::default() };
    for pid in pids {
        let Some(total) = processes::bytes_written(pid) else { continue };
        match written.get(&pid) {
            Some(&(at, before)) if now.duration_since(at) >= Duration::from_millis(200) => {
                let rate = total.saturating_sub(before) as f64 / now.duration_since(at).as_secs_f64();
                found.rates.insert(pid, rate);
                found.written.insert(pid, (now, total));
            }
            // Asked again too soon: measured next time.
            Some(&earlier) => {
                found.written.insert(pid, earlier);
            }
            None => {
                found.written.insert(pid, (now, total));
            }
        }
    }
    found
}

/// A file as its row shows it.
struct Row {
    path: PathBuf,
    name: SharedString,
    folder: SharedString,
    kind: SharedString,
    size: SharedString,
    created: SharedString,
    changed: SharedString,
    changes: SharedString,
    process: SharedString,
    rate: SharedString,
    /// What sorts: the size, when made, when changed last, how often, the
    /// write rate.
    bytes: Option<u64>,
    made: Option<SystemTime>,
    last: SystemTime,
    count: u32,
    per_second: Option<f64>,
    removed: bool,
    /// The processes holding it, one per line (the tooltip of its cells).
    holders: Option<String>,
    /// What each column's value filter compares, in the columns' order.
    values: [String; 9],
}

impl Row {
    fn new(path: PathBuf, entry: &Entry, looked: &Looked, now: Instant) -> Self {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let folder = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
        let made = looked.created.get(&path).copied().flatten();
        let held = looked.holders.get(&path).filter(|held| !held.is_empty());
        let process = held.map(|held| held.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        let holders = held.map(|held| held.iter().map(|p| format!("{} ({})", p.name, p.pid)).collect::<Vec<_>>().join("\n"));
        let fresh = now.saturating_duration_since(entry.seen) < FRESH;
        // Only while the file is being written: the most any of its
        // processes writes.
        let per_second = held.filter(|_| fresh).and_then(|held| {
            held.iter().filter_map(|p| looked.rates.get(&p.pid).copied()).fold(None, |most: Option<f64>, rate| Some(most.map_or(rate, |m| m.max(rate))))
        });
        let kind = kind_text(entry.kind);
        let values = [
            value_filter::first_letter(&name),
            value_filter::or_dash(folder.as_str()),
            kind.to_string(),
            entry.size.map_or_else(|| value_filter::or_dash(""), value_filter::size_bucket),
            day(made),
            day(Some(entry.last)),
            value_filter::count_bucket(u64::from(entry.changes)),
            value_filter::or_dash(process.as_str()),
            per_second.map_or_else(|| value_filter::or_dash(""), |rate| format!("{}/s", value_filter::size_bucket(rate as u64))),
        ];
        Self {
            name: name.into(),
            folder: folder.into(),
            kind: kind.into(),
            size: entry.size.map(format::bytes).unwrap_or_default().into(),
            created: made.map(when).unwrap_or_default().into(),
            changed: when(entry.last).into(),
            changes: format::count(u64::from(entry.changes)).into(),
            process: process.into(),
            rate: per_second.map(rate_text).unwrap_or_default().into(),
            bytes: entry.size,
            made,
            last: entry.last,
            count: entry.changes,
            per_second,
            removed: entry.kind == Kind::Removed,
            holders,
            values,
            path,
        }
    }

    fn value(&self, col: Col) -> &str {
        &self.values[col as usize]
    }

    fn passes(&self, filters: &HashMap<Col, HashSet<String>>) -> bool {
        filters.iter().all(|(&col, chosen)| chosen.contains(self.value(col)))
    }

    fn text(&self, col: Col) -> &SharedString {
        match col {
            Col::Name => &self.name,
            Col::Folder => &self.folder,
            Col::Kind => &self.kind,
            Col::Size => &self.size,
            Col::Created => &self.created,
            Col::Changed => &self.changed,
            Col::Changes => &self.changes,
            Col::Process => &self.process,
            Col::Rate => &self.rate,
        }
    }
}

/// The table of the files changed.
#[derive(Default)]
pub struct ChangesTable {
    rows: std::sync::Arc<Vec<Row>>,
    /// Indexes into `rows`, in the order shown – those the filters let through.
    order: Vec<usize>,
    /// Sorted by this column, and whether the other way round (`None`:
    /// changed last first).
    sort: Option<(Col, bool)>,
    filters: HashMap<Col, HashSet<String>>,
    popup: Option<Popup<Col>>,
    /// The columns in the order shown (moved by dragging their titles).
    cols: Cols,
    /// What the column borders were dragged to, per column.
    widths: HashMap<Col, Pixels>,
    measure: Measure,
    /// The panel, for the rows' menu.
    panel: Option<WeakEntity<ChangesPanel>>,
}

/// The columns in the order shown.
struct Cols(Vec<Col>);

impl Default for Cols {
    fn default() -> Self {
        Self(COLUMNS.to_vec())
    }
}

impl ChangesTable {
    /// The column shown at `col_ix`.
    fn col(&self, col_ix: usize) -> Col {
        self.cols.0.get(col_ix).copied().unwrap_or(Col::Name)
    }

    /// Where `col` is shown.
    #[cfg(test)]
    pub fn col_ix(&self, col: Col) -> usize {
        self.cols.0.iter().position(|&c| c == col).unwrap_or(0)
    }

    /// The widths dragged to, in the order shown: each kept with its column.
    fn set_widths(&mut self, widths: &[Pixels]) {
        self.widths = self.cols.0.iter().copied().zip(widths.iter().copied()).collect();
    }

    fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = std::sync::Arc::new(rows);
        self.sort_rows();
    }

    /// The paths in the order shown (tests).
    #[cfg(test)]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.order.iter().map(|&ix| self.rows[ix].path.clone()).collect()
    }

    fn row(&self, row_ix: usize) -> Option<&Row> {
        self.order.get(row_ix).and_then(|&ix| self.rows.get(ix))
    }

    fn sort_by(&mut self, col: Col) {
        self.sort = Some(match self.sort {
            Some((sorted, descending)) if sorted == col => (col, !descending),
            _ => (col, col.is_number()),
        });
        self.sort_rows();
    }

    fn set_filter(&mut self, col: Col, chosen: Chosen) {
        match chosen {
            Some(chosen) => self.filters.insert(col, chosen),
            None => self.filters.remove(&col),
        };
        self.sort_rows();
    }

    fn sort_rows(&mut self) {
        let rows = &self.rows;
        let mut order: Vec<usize> = (0..rows.len()).collect();
        let (col, descending) = self.sort.unwrap_or((Col::Changed, true));
        // Ties: changed last first, then by path.
        let lower = |ix: usize| (rows[ix].name.to_lowercase(), rows[ix].path.clone());
        match col {
            Col::Name => order.sort_by_cached_key(|&ix| lower(ix)),
            Col::Folder => order.sort_by(|&a, &b| rows[a].path.cmp(&rows[b].path)),
            Col::Kind => order.sort_by_cached_key(|&ix| (rows[ix].kind.to_lowercase(), lower(ix))),
            Col::Size => order.sort_by_key(|&ix| (rows[ix].bytes, rows[ix].last)),
            Col::Created => order.sort_by_key(|&ix| (rows[ix].made, rows[ix].last)),
            Col::Changed => order.sort_by(|&a, &b| rows[a].last.cmp(&rows[b].last).then_with(|| rows[b].path.cmp(&rows[a].path))),
            Col::Changes => order.sort_by_key(|&ix| (rows[ix].count, rows[ix].last)),
            Col::Process => order.sort_by_cached_key(|&ix| (rows[ix].process.to_lowercase(), rows[ix].last)),
            Col::Rate => order.sort_by(|&a, &b| {
                let rate = |ix: usize| rows[ix].per_second.unwrap_or(-1.0);
                rate(a).total_cmp(&rate(b)).then_with(|| rows[a].last.cmp(&rows[b].last))
            }),
        }
        if descending {
            order.reverse();
        }
        if !self.filters.is_empty() {
            order.retain(|&ix| rows[ix].passes(&self.filters));
        }
        self.order = order;
    }
}

/// Opens the value filter of `col` at `at` (see `archive_table`).
fn open_filter(table: &mut TableState<ChangesTable>, col: Col, at: Point<Pixels>, window: &mut Window, cx: &mut Context<TableState<ChangesTable>>) {
    fn slot(table: &mut TableState<ChangesTable>) -> &mut Option<Popup<Col>> {
        &mut table.delegate_mut().popup
    }
    let list = table.delegate();
    let chosen = list.filters.get(&col).cloned();
    let rows = list.rows.clone();
    let mut others = list.filters.clone();
    others.remove(&col);
    let apply = |table: &mut TableState<ChangesTable>, col, chosen, cx: &mut Context<TableState<ChangesTable>>| {
        table.delegate_mut().set_filter(col, chosen);
        table.refresh(cx);
        cx.notify();
    };
    let mut popup = Popup::open(col, col.title(), chosen, at, slot, apply, window, cx);
    let count = move || value_filter::count(rows.iter().filter(|row| row.passes(&others)).map(|row| row.value(col).to_string()));
    popup.count(false, count, |counts| counts, cx);
    table.delegate_mut().popup = Some(popup);
    cx.notify();
}

impl TableDelegate for ChangesTable {
    /// A column title was dragged from `col_ix` to `to_ix` (its place once
    /// it is taken out); its width goes with it.
    fn move_column(&mut self, col_ix: usize, to_ix: usize, _: &mut Window, _: &mut Context<TableState<Self>>) {
        let cols = &mut self.cols.0;
        if col_ix < cols.len() && col_ix != to_ix {
            let col = cols.remove(col_ix);
            cols.insert(to_ix.min(cols.len()), col);
        }
    }

    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.order.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let col = self.col(col_ix);
        let (key, width) = match col {
            Col::Name => ("name", 200.),
            Col::Folder => ("folder", 260.),
            Col::Kind => ("kind", 80.),
            Col::Size => ("size", 80.),
            Col::Created => ("created", 120.),
            Col::Changed => ("changed", 120.),
            Col::Changes => ("changes", 80.),
            Col::Process => ("process", 140.),
            Col::Rate => ("rate", 90.),
        };
        let width = self.widths.get(&col).copied().unwrap_or(px(width));
        let mut column = Column::new(key, col.title()).width(width);
        if col.is_number() {
            column = column.text_right();
        }
        match self.sort {
            Some((sorted, false)) if sorted == col => column.ascending(),
            Some((sorted, true)) if sorted == col => column.descending(),
            _ => column,
        }
    }

    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let col = self.col(col_ix);
        let filtered = self.filters.contains_key(&col);
        let open = self.popup.as_ref().is_some_and(|popup| popup.key == col);
        let primary = cx.theme().primary;
        let tip = match col {
            Col::Process => Some(tr!("The program that has the file open (found by asking while it changes)")),
            Col::Rate => Some(tr!("How much that program writes per second – in all: exact only if it writes nothing else")),
            _ => None,
        };
        h_flex()
            .id(("changes-head", col_ix))
            .debug_selector(move || format!("changes-head-{col_ix}"))
            .size_full()
            .gap_1()
            .cursor_pointer()
            .when(col.is_number(), |this| this.justify_end())
            .when(open, |this| this.text_color(primary))
            .child(col.title())
            .when(filtered, |this| this.child(Icon::new(IconName::Funnel).xsmall().text_color(primary)))
            .when_some(tip, |this, tip| this.tooltip(move |window, cx| Tooltip::new(tip).build(window, cx)))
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

    fn render_header(&mut self, _: &mut Window, _: &mut Context<TableState<Self>>) -> Stateful<Div> {
        div().id("header").children(self.popup.as_ref().map(|popup| popup.render()))
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        let col = self.col(col_ix);
        self.sort = match sort {
            ColumnSort::Default => None,
            ColumnSort::Ascending => Some((col, false)),
            ColumnSort::Descending => Some((col, true)),
        };
        self.sort_rows();
        cx.notify();
    }

    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        div()
            .id(("changes-row", row_ix))
            .debug_selector(move || format!("changes-row-{row_ix}"))
            .when(!crate::lines::enabled(cx), |row| row.border_color(transparent_black()))
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        if col_ix == 0 {
            self.measure.remember(window);
        }
        let col = self.col(col_ix);
        let Some(row) = self.row(row_ix) else { return div().into_any_element() };
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let text = row.text(col).clone();
        let cell = div().w_full().overflow_hidden().text_ellipsis().whitespace_nowrap();
        match col {
            Col::Name => h_flex()
                .w_full()
                .gap_1p5()
                .child(Icon::new(IconName::File).xsmall().text_color(muted))
                .child(
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(if row.removed { muted } else { fg })
                        .when(row.removed, |this| this.line_through())
                        .child(text),
                )
                .into_any_element(),
            Col::Process | Col::Rate => {
                let tip = match col {
                    Col::Rate => row.holders.clone().map(|holders| format!("{holders}\n{}", tr!("What it writes in all – to this file and to others, if any"))),
                    _ => row.holders.clone(),
                };
                cell.id(("changes-cell", row_ix * COLUMNS.len() + col as usize))
                    .when(col == Col::Rate, |this| this.text_right())
                    .text_color(fg)
                    .child(text)
                    .when_some(tip, |this, tip| this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
                    .into_any_element()
            }
            _ if col.is_number() => cell.text_right().text_color(muted).child(text).into_any_element(),
            _ => cell.text_color(muted).child(text).into_any_element(),
        }
    }

    fn fit_column(&mut self, col_ix: usize, window: &mut Window, _: &mut Context<TableState<Self>>) -> Option<Pixels> {
        let col = self.col(col_ix);
        let measure = &self.measure;
        let cells = self.rows.iter().map(|row| {
            let text = measure.text(row.text(col), window);
            if col == Col::Name { measure.rems(0.75 + 0.375, window) + text } else { text }
        });
        let mut title = measure.text(col.title(), window);
        if self.sort.is_some_and(|(sorted, _)| sorted == col) {
            title += measure.sort_arrow(window);
        }
        widest(cells.chain([title]))
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let col = self.col(col_ix);
        self.row(row_ix).map(|row| row.text(col).clone())
    }

    /// A row's menu: show its file, or leave it (or its folder) out.
    fn context_menu(&mut self, row_ix: usize, menu: PopupMenu, _: &mut Window, _: &mut Context<TableState<Self>>) -> PopupMenu {
        let (Some(row), Some(panel)) = (self.row(row_ix), self.panel.clone()) else { return menu };
        let (path, show) = (row.path.clone(), panel.clone());
        let menu = menu.item(PopupMenuItem::new(tr!("Show in its folder")).icon(Icon::new(IconName::FolderOpen)).on_click(move |_, _, cx| {
            show.update(cx, |_, cx| cx.emit(ChangesEvent::ShowFile(path.clone()))).ok();
        }));
        let exclude: Excluder = Rc::new(move |path, folder, cx| {
            panel.update(cx, |panel, cx| panel.exclude(&path, folder, cx)).ok();
        });
        exclude_items(menu.separator(), &row.path, exclude)
    }
}

/// Leaves out a file (`false`) or a folder (`true`) by its path.
pub type Excluder = Rc<dyn Fn(PathBuf, bool, &mut App)>;

/// "Exclude this file" and "Exclude folder “…”" for the file at `path`
/// changed: into the own filter, by the whole path (see
/// [`ChangesPanel::exclude`]).
pub fn exclude_items(menu: PopupMenu, path: &Path, exclude: Excluder) -> PopupMenu {
    let (file, again) = (path.to_path_buf(), exclude.clone());
    let menu = menu.item(PopupMenuItem::new(tr!("Exclude this file")).icon(Icon::new(IconName::FileX)).on_click(move |_, _, cx| exclude(file.clone(), false, cx)));
    let Some(folder) = path.parent().filter(|folder| folder.file_name().is_some()) else { return menu };
    let name = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = folder.to_path_buf();
    menu.item(
        PopupMenuItem::new(tr!("Exclude folder “{name}”", name = name))
            .icon(Icon::new(IconName::FolderX))
            .on_click(move |_, _, cx| again(folder.clone(), true, cx)),
    )
}

pub struct ChangesPanel {
    activity: activity::Shared,
    table: Entity<TableState<ChangesTable>>,
    /// The own filter's chips.
    editor: Entity<ExclusionEditor>,
    focus: FocusHandle,
    /// Counting (the panel is open).
    open: bool,
    /// The own filter's chips show (under the head row).
    editing: bool,
    /// Counted since.
    since: Option<SystemTime>,
    /// Paused (the log takes nothing in) since this moment: the rows show
    /// what they showed then, rates too.
    frozen: Option<Instant>,
    /// The log as last taken from the activity, and the activity's
    /// generation then.
    log: Vec<(PathBuf, Entry)>,
    generation: Option<u64>,
    looked: Looked,
    /// Some row shows a write rate.
    rates_shown: bool,
    /// A round asking for processes and dates, on a thread.
    looking: Option<Task<()>>,
    /// The row the selection was just moved to, with its file (not chosen).
    kept: Option<usize>,
    /// Brings the table up to date every second, while open.
    _ticker: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ChangesPanel {
    pub fn new(activity: activity::Shared, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let own = crate::changes::options(cx).own;
        let editor = cx.new(|cx| ExclusionEditor::stored_in(OWN_FILE, own, tr!("Custom filter"), window, cx));
        crate::changes::set_own(editor.read(cx).exclusions().clone(), cx);
        let table = cx.new(|cx| TableState::new(ChangesTable::default(), window, cx).col_selectable(false));
        let panel = cx.entity().downgrade();
        table.update(cx, |t, _| t.delegate_mut().panel = Some(panel));
        let subscriptions = vec![
            cx.subscribe(&editor, |this, editor, event: &ExclusionEditorEvent, cx| {
                if let ExclusionEditorEvent::Changed = event {
                    let (exclusions, active) = (editor.read(cx).exclusions().clone(), editor.read(cx).is_active());
                    crate::changes::set_own(exclusions, cx);
                    let options = crate::changes::options(cx);
                    if options.own != active {
                        crate::changes::set_options(crate::changes::Options { own: active, ..options }, cx);
                    }
                    // What it leaves out leaves the table at once.
                    this.refresh(cx);
                }
            }),
            cx.subscribe(&table, |this, table, event: &TableEvent, cx| match event {
                TableEvent::ColumnWidthsChanged(widths) => table.update(cx, |t, _| t.delegate_mut().set_widths(widths)),
                TableEvent::DoubleClickedRow(ix) => {
                    if let Some(path) = this.table.read(cx).delegate().row(*ix).map(|row| row.path.clone()) {
                        cx.emit(ChangesEvent::ShowFile(path));
                    }
                }
                // Chosen (clicked, or arrowed to) – not the selection kept on
                // its file while the rows move (see `show`).
                TableEvent::SelectRow(ix) => {
                    if this.kept.take() == Some(*ix) {
                        return;
                    }
                    if let Some(path) = this.table.read(cx).delegate().row(*ix).map(|row| row.path.clone()) {
                        cx.emit(ChangesEvent::Chosen(path));
                    }
                }
                _ => {}
            }),
        ];
        Self {
            activity,
            table,
            editor,
            focus: cx.focus_handle(),
            open: false,
            editing: false,
            since: None,
            frozen: None,
            log: Vec::new(),
            generation: None,
            looked: Looked::default(),
            rates_shown: false,
            looking: None,
            kept: None,
            _ticker: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opened, it counts from now on; closed, what it counted is dropped.
    pub fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.open == open {
            return;
        }
        self.open = open;
        let mut activity = Activity::lock(&self.activity);
        if open {
            activity.open_log(SystemTime::now());
            self.since = activity.log_since();
            drop(activity);
            self._ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(EVERY).await;
                    if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                        break;
                    }
                }
            }));
            self.refresh(cx);
        } else {
            activity.close_log();
            drop(activity);
            self._ticker = None;
            self.looking = None;
            self.looked = Looked::default();
            self.log.clear();
            self.generation = None;
            self.since = None;
            self.frozen = None;
            self.table.update(cx, |t, cx| {
                t.delegate_mut().set_rows(Vec::new());
                t.refresh(cx);
            });
        }
        cx.notify();
    }

    /// The own filter switched on or off (from the folder tree's menu): its
    /// main switch, which tells the options.
    pub fn set_own_filter(&mut self, on: bool, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| editor.set_active(on, cx));
        cx.notify();
    }

    /// Leaves out the file or folder at `path` from now on: a chip of the
    /// own filter, by its whole path, the filter switched on.
    pub fn exclude(&mut self, path: &Path, folder: bool, cx: &mut Context<Self>) {
        let kind = if folder { ExclusionKind::Folder } else { ExclusionKind::File };
        let value = path.display().to_string();
        self.editor.update(cx, |editor, cx| editor.exclude(kind, value, cx));
    }

    /// The own filter's chips shown (or hidden).
    pub fn set_editing(&mut self, editing: bool, cx: &mut Context<Self>) {
        self.editing = editing;
        cx.notify();
    }

    /// "Pause": nothing is counted, the table stands still – until
    /// resumed. For every panel (they share the log).
    pub fn set_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        Activity::lock(&self.activity).pause_log(paused);
        self.refresh(cx);
    }

    /// "Reset": counted anew from now on.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let mut activity = Activity::lock(&self.activity);
        activity.reset_log(SystemTime::now());
        self.since = activity.log_since();
        drop(activity);
        self.looked = Looked::default();
        self.looking = None;
        self.refresh(cx);
    }

    /// Takes the activity's log anew (if it changed) and starts a round
    /// asking for processes and dates; the table follows.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let activity = Activity::lock(&self.activity);
        let generation = activity.generation();
        let changed = self.generation != Some(generation);
        if changed {
            self.log = activity.log();
            self.since = activity.log_since();
            self.generation = Some(generation);
        }
        let paused = activity.log_paused();
        drop(activity);
        match (paused, self.frozen) {
            // Paused (here or in another window): no round asks on.
            (true, None) => {
                self.frozen = Some(Instant::now());
                self.looking = None;
            }
            (false, Some(_)) => self.frozen = None,
            _ => {}
        }
        if paused {
            if changed {
                self.show(cx);
            }
            return;
        }
        self.ask(cx);
        // Rates shown go once their files rest.
        if changed || self.rates_shown {
            self.show(cx);
        }
    }

    /// A round on a thread, unless one is running: who has the files open
    /// that changed just now, how much they write, when files were made.
    fn ask(&mut self, cx: &mut Context<Self>) {
        if self.looking.is_some() {
            return;
        }
        let now = Instant::now();
        let mut fresh: Vec<&(PathBuf, Entry)> =
            self.log.iter().filter(|(_, e)| e.kind != Kind::Removed && now.saturating_duration_since(e.seen) < FRESH).collect();
        fresh.sort_by_key(|(_, e)| std::cmp::Reverse(e.seen));
        let fresh: Vec<PathBuf> = fresh.into_iter().take(ASKED_AT_ONCE).map(|(path, _)| path.clone()).collect();
        // Those known for files written just now are measured on, even
        // when the file is not open the moment it is asked.
        let known: Vec<u32> = self
            .log
            .iter()
            .filter(|(_, e)| now.saturating_duration_since(e.seen) < FRESH)
            .filter_map(|(path, _)| self.looked.holders.get(path))
            .flat_map(|held| held.iter().map(|p| p.pid))
            .collect();
        let unmade: Vec<PathBuf> = self
            .log
            .iter()
            .filter(|(path, e)| e.kind != Kind::Removed && !self.looked.created.contains_key(path))
            .take(MADE_AT_ONCE)
            .map(|(path, _)| path.clone())
            .collect();
        let ask = Ask { fresh, known, unmade };
        if ask.is_empty() {
            self.looked.rates.clear();
            self.looked.written.clear();
            return;
        }
        let written = self.looked.written.clone();
        let job = cx.background_executor().spawn(async move { look(ask, written) });
        self.looking = Some(cx.spawn(async move |this, cx| {
            let found = job.await;
            this.update(cx, |this, cx| this.found(found, cx)).ok();
        }));
    }

    fn found(&mut self, found: Found, cx: &mut Context<Self>) {
        self.looking = None;
        let looked = &mut self.looked;
        // Not found open now: the process found before stays.
        for (path, held) in found.holders {
            if !held.is_empty() {
                looked.holders.insert(path, held);
            }
        }
        looked.created.extend(found.created);
        // A process asked again too soon keeps the rate measured before;
        // one no longer asked has none.
        looked.rates.retain(|pid, _| found.written.contains_key(pid));
        looked.rates.extend(found.rates);
        looked.written = found.written;
        // What left the log is forgotten.
        let kept: HashSet<&Path> = self.log.iter().map(|(path, _)| path.as_path()).collect();
        looked.holders.retain(|path, _| kept.contains(path.as_path()));
        looked.created.retain(|path, _| kept.contains(path.as_path()));
        self.show(cx);
    }

    /// The table made anew from the log, the selection kept on its file.
    fn show(&mut self, cx: &mut Context<Self>) {
        let now = self.frozen.unwrap_or_else(Instant::now);
        let rows: Vec<Row> = self.log.iter().map(|(path, entry)| Row::new(path.clone(), entry, &self.looked, now)).collect();
        self.rates_shown = rows.iter().any(|row| row.per_second.is_some());
        let kept = self.table.update(cx, |table, cx| {
            let selected = table.selected_row().and_then(|ix| table.delegate().row(ix).map(|row| row.path.clone()));
            table.delegate_mut().set_rows(rows);
            let kept = match selected.and_then(|path| table.delegate().order.iter().position(|&ix| table.delegate().rows[ix].path == path)) {
                Some(ix) if table.selected_row() != Some(ix) => {
                    table.set_selected_row(ix, cx);
                    Some(ix)
                }
                Some(_) => None,
                None => {
                    if table.selected_row().is_some() {
                        table.clear_selection(cx);
                    }
                    None
                }
            };
            table.refresh(cx);
            kept
        });
        // Not chosen: the preview keeps what it shows.
        if kept.is_some() {
            self.kept = kept;
        }
        cx.notify();
    }

    /// The table (tests).
    #[cfg(test)]
    pub fn table(&self) -> &Entity<TableState<ChangesTable>> {
        &self.table
    }

    fn render_head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let options = crate::changes::options(cx);
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let files = self.log.len();
        let since = self.since.map(when).unwrap_or_default();
        let mut summary = trn!(files, "{n} file changed since {time}", "{n} files changed since {time}", time = since);
        if files >= LOG_KEPT {
            summary = format!("{summary} · {}", tr!("those changed longest ago leave"));
        }
        let paused = self.frozen.is_some();
        if paused {
            summary = format!("{summary} · {}", tr!("paused"));
        }
        h_flex()
            .px_2()
            .py_1()
            .gap_3()
            .text_xs()
            .text_color(muted)
            .border_b_1()
            .border_color(border)
            .child(div().debug_selector(|| "changes-summary".into()).flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(summary))
            .child(
                Switch::new("changes-system")
                    .small()
                    .checked(options.system)
                    .label(tr!("Exclude system files"))
                    .on_click(|checked: &bool, _, cx| {
                        let options = crate::changes::options(cx);
                        crate::changes::set_options(crate::changes::Options { system: *checked, ..options }, cx);
                    }),
            )
            .child(
                Button::new("changes-own")
                    .xsmall()
                    .ghost()
                    .selected(self.editing)
                    .icon(Icon::new(IconName::Funnel))
                    .label(if options.own { tr!("Custom filter (on)") } else { tr!("Custom filter") })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_editing(!this.editing, cx))),
            )
            .child(
                Button::new("changes-pause")
                    .xsmall()
                    .ghost()
                    .selected(paused)
                    .icon(Icon::new(if paused { IconName::Play } else { IconName::Pause }))
                    .label(if paused { tr!("Resume") } else { tr!("Pause") })
                    .tooltip(if paused {
                        tr!("Count on from now – what changed meanwhile is not counted")
                    } else {
                        tr!("Count nothing for now: the table stands still")
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_paused(!paused, cx))),
            )
            .child(
                Button::new("changes-reset")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::RotateCcw))
                    .label(tr!("Reset"))
                    .tooltip(tr!("Forget what was counted and count anew from now on"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset(cx))),
            )
    }
}

/// Height of a row at 100 % zoom (as the archive table's).
const ROW: f32 = 22.0;

impl Render for ChangesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let empty = self.log.is_empty();
        let row = crate::zoom::scaled(ROW, cx);
        v_flex()
            .id("changes-panel")
            .track_focus(&self.focus)
            .size_full()
            .child(self.render_head(cx))
            .when(self.editing, |this| this.child(div().px_2().py_1().child(self.editor.clone())))
            .child(if empty {
                div()
                    .flex_1()
                    .p_4()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("No file changed since. On Linux and on USB drives, only changes in folders shown are seen."))
                    .into_any_element()
            } else {
                div().id("changes-table").flex_1().min_h_0().text_xs().child(DataTable::new(&self.table).with_size(Size::Size(row))).into_any_element()
            })
    }
}

impl Focusable for ChangesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Drop for ChangesPanel {
    fn drop(&mut self) {
        if self.open {
            Activity::lock(&self.activity).close_log();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::time::{Duration, Instant, SystemTime};

    use gpui_kit::component::table::TableDelegate as _;
    use gpui_kit::{AppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext, VisualTestContext, point, px, size};
    use platzwart_core::activity::{Activity, Filter, Heard, Kind, Shared};
    use platzwart_shell::processes::Process;

    use super::{Ask, COLUMNS, ChangesEvent, ChangesPanel, Col, Found, look};

    /// A place no system folder is in (the files need not be there).
    fn root() -> PathBuf {
        if cfg!(windows) { PathBuf::from(r"C:\Daten") } else { PathBuf::from("/daten") }
    }

    fn file(path: &Path, kind: Kind, size: u64) -> Heard {
        Heard::File { path: path.to_path_buf(), kind, size }
    }

    /// The panel in a window never shown, counting `activity`.
    fn panel_window<'a>(cx: &'a mut TestAppContext, activity: &Shared) -> (Entity<ChangesPanel>, &'a mut VisualTestContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| crate::changes::init(activity.clone(), cx));
        let activity = activity.clone();
        let (panel, cx) = cx.add_window_view(move |window, cx| ChangesPanel::new(activity, window, cx));
        cx.simulate_resize(size(px(1400.), px(500.)));
        cx.run_until_parked();
        (panel, cx)
    }

    fn paths(panel: &Entity<ChangesPanel>, cx: &mut VisualTestContext) -> Vec<PathBuf> {
        panel.read_with(cx, |p, cx| p.table().read(cx).delegate().paths())
    }

    fn cell(panel: &Entity<ChangesPanel>, cx: &mut VisualTestContext, row: usize, col: Col) -> String {
        panel.read_with(cx, |p, cx| p.table().read(cx).delegate().row(row).map(|r| r.text(col).to_string()).unwrap_or_default())
    }

    /// Counted from the moment it opens: what changed before is not in
    /// it. Each file once, how often it changed, of what kind (made since:
    /// new), the one changed last at the top. A double-click on a row
    /// shows its file; "Reset" counts anew; closed, the count is gone.
    #[gpui_kit::test]
    fn counts_from_opening(cx: &mut TestAppContext) {
        let activity = Activity::shared(Filter::default());
        let (panel, cx) = panel_window(cx, &activity);
        let (events, chosen) = (Rc::new(RefCell::new(Vec::<PathBuf>::new())), Rc::new(RefCell::new(Vec::<PathBuf>::new())));
        let (record, record_chosen) = (events.clone(), chosen.clone());
        cx.update(|_, cx| {
            cx.subscribe(&panel, move |_, event: &ChangesEvent, _| match event {
                ChangesEvent::ShowFile(path) => record.borrow_mut().push(path.clone()),
                ChangesEvent::Chosen(path) => record_chosen.borrow_mut().push(path.clone()),
            })
            .detach();
        });
        let (a, b) = (root().join("a.txt"), root().join("unter").join("b.log"));
        let start = SystemTime::now();
        let take = |heard: Heard, second: u64| {
            Activity::lock(&activity).take(&[heard], Instant::now(), start + Duration::from_secs(second));
        };
        take(file(&a, Kind::Modified, 1), 0);
        panel.update(cx, |p, cx| p.set_open(true, cx));
        cx.run_until_parked();
        assert_eq!(paths(&panel, cx), Vec::<PathBuf>::new(), "before it opened: not counted");
        assert!(cx.debug_bounds("changes-summary").is_some());

        take(file(&a, Kind::Created, 5), 1);
        take(file(&a, Kind::Modified, 7), 2);
        take(file(&b, Kind::Modified, 3), 3);
        panel.update(cx, |p, cx| p.refresh(cx));
        cx.run_until_parked();
        assert_eq!(paths(&panel, cx), [b.clone(), a.clone()], "the one changed last at the top");
        assert_eq!(cell(&panel, cx, 1, Col::Changes), "2");
        assert_eq!(cell(&panel, cx, 1, Col::Kind), super::kind_text(Kind::Created), "made since: new");
        assert_eq!(cell(&panel, cx, 1, Col::Size), platzwart_core::format::bytes(7));
        assert_eq!(cell(&panel, cx, 0, Col::Kind), super::kind_text(Kind::Modified));
        assert_eq!(cell(&panel, cx, 0, Col::Folder), root().join("unter").display().to_string());

        // Sorted by how often: a first.
        let changes = COLUMNS.iter().position(|&c| c == Col::Changes).unwrap();
        let head = cx.debug_bounds(format!("changes-head-{changes}").leak()).expect("the title");
        cx.simulate_click(head.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(paths(&panel, cx), [a.clone(), b.clone()], "most changes first");

        // A double-click shows the file.
        let row = cx.debug_bounds("changes-row-1").expect("b's row");
        let at = row.center();
        cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count: 2, first_mouse: false });
        cx.simulate_event(MouseUpEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count: 2 });
        cx.run_until_parked();
        assert_eq!(*events.borrow(), std::slice::from_ref(&b));
        assert_eq!(*chosen.borrow(), std::slice::from_ref(&b), "chosen with the click: for the preview");

        // Changed more often, b moves up: the selection goes with it, but
        // that is not choosing it (the preview may show another file by now).
        take(file(&b, Kind::Modified, 4), 4);
        take(file(&b, Kind::Modified, 5), 4);
        panel.update(cx, |p, cx| p.refresh(cx));
        cx.run_until_parked();
        assert_eq!(paths(&panel, cx), [b.clone(), a.clone()]);
        assert_eq!(panel.read_with(cx, |p, cx| p.table().read(cx).selected_row()), Some(0), "the selection with its file");
        assert_eq!(chosen.borrow().len(), 1, "kept, not chosen");
        let row = cx.debug_bounds("changes-row-1").expect("a's row");
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*chosen.borrow(), [b.clone(), a.clone()], "clicked: chosen");

        // A rename takes its count along; a removal stays, as deleted.
        Activity::lock(&activity).take(&[Heard::Removed(b.clone())], Instant::now(), start + Duration::from_secs(4));
        panel.update(cx, |p, cx| p.refresh(cx));
        cx.run_until_parked();
        let ix = paths(&panel, cx).iter().position(|p| *p == b).unwrap();
        assert_eq!(cell(&panel, cx, ix, Col::Kind), super::kind_text(Kind::Removed));

        // Reset: counted anew.
        panel.update(cx, |p, cx| p.reset(cx));
        cx.run_until_parked();
        assert_eq!(paths(&panel, cx), Vec::<PathBuf>::new(), "reset");
        take(file(&a, Kind::Modified, 8), 5);
        panel.update(cx, |p, cx| p.refresh(cx));
        assert_eq!(paths(&panel, cx), std::slice::from_ref(&a));
        assert_eq!(cell(&panel, cx, 0, Col::Changes), "1", "counted from the reset on");

        // Closed: nothing counted any more.
        panel.update(cx, |p, cx| p.set_open(false, cx));
        assert!(Activity::lock(&activity).log_since().is_none(), "the log is dropped");
        assert_eq!(paths(&panel, cx), Vec::<PathBuf>::new());
        // Two panels (two windows): counted while either is open; one
        // gone (its window closed) counts as closed.
        let other = cx.update(|window, cx| cx.new(|cx| ChangesPanel::new(activity.clone(), window, cx)));
        other.update(cx, |p, cx| p.set_open(true, cx));
        panel.update(cx, |p, cx| p.set_open(true, cx));
        panel.update(cx, |p, cx| p.set_open(false, cx));
        assert!(Activity::lock(&activity).log_since().is_some(), "the other one still counts");
        drop(other);
        cx.update(|_, _| {});
        assert!(Activity::lock(&activity).log_since().is_none(), "the panel gone: the log too");
    }

    /// Left out from the rows' menu: a file by its whole path (not others
    /// of its name), then its folder with all below it – chips of the own
    /// filter, which is switched on by it. What they leave out leaves the
    /// table and the files changed last at once, and is not counted again.
    #[gpui_kit::test]
    fn excluded_from_the_menu(cx: &mut TestAppContext) {
        let activity = Activity::shared(Filter::default());
        let (panel, cx) = panel_window(cx, &activity);
        let unter = root().join("unter");
        let (a, b, c, d) = (unter.join("a.txt"), unter.join("tief").join("b.txt"), root().join("c.txt"), root().join("anders").join("a.txt"));
        let take_all = |activity: &Shared| {
            let heard: Vec<Heard> = [&a, &b, &c, &d].iter().map(|path| file(path, Kind::Modified, 1)).collect();
            Activity::lock(activity).take(&heard, Instant::now(), SystemTime::now());
        };
        panel.update(cx, |p, cx| p.set_open(true, cx));
        take_all(&activity);
        panel.update(cx, |p, cx| p.refresh(cx));
        let sorted = |cx: &mut VisualTestContext| {
            let mut paths = paths(&panel, cx);
            paths.sort();
            paths
        };
        let all = {
            let mut all = vec![a.clone(), b.clone(), c.clone(), d.clone()];
            all.sort();
            all
        };
        assert_eq!(sorted(cx), all);
        assert!(!cx.update(|_, cx| crate::changes::options(cx).own));

        panel.update(cx, |p, cx| p.exclude(&a, false, cx));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| crate::changes::options(cx).own), "the own filter switched on");
        assert!(!sorted(cx).contains(&a), "that file left out");
        assert!(sorted(cx).contains(&d), "another of its name stays");
        take_all(&activity);
        panel.update(cx, |p, cx| p.refresh(cx));
        assert!(!sorted(cx).contains(&a), "and not counted again");

        panel.update(cx, |p, cx| p.exclude(&unter, true, cx));
        cx.run_until_parked();
        let mut left = vec![c.clone(), d.clone()];
        left.sort();
        assert_eq!(sorted(cx), left, "the folder with all below it");
        let recent = Activity::lock(&activity).recent(8).into_iter().map(|r| r.path).collect::<Vec<_>>();
        assert!(!recent.contains(&b) && recent.contains(&c), "also from the files changed last: {recent:?}");

        // Switched off, the chips stay but leave out nothing.
        panel.update(cx, |p, cx| p.set_own_filter(false, cx));
        cx.run_until_parked();
        assert!(!cx.update(|_, cx| crate::changes::options(cx).own));
        take_all(&activity);
        panel.update(cx, |p, cx| p.refresh(cx));
        assert_eq!(sorted(cx), all);
    }

    /// Which process has a file open, and how much it writes per second
    /// (this test's own process, writing to a file it holds open); a file
    /// nobody holds has no process. When a file was made is read too.
    #[test]
    fn who_writes() {
        let dir = std::env::temp_dir().join(format!("platzwart-who-writes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let (held, closed) = (dir.join("offen.bin"), dir.join("zu.bin"));
        std::fs::write(&closed, b"x").unwrap();
        let mut writing = std::fs::File::create(&held).unwrap();
        let chunk = vec![7u8; 1 << 20];
        writing.write_all(&chunk).unwrap();
        writing.sync_all().unwrap();

        let me = std::process::id();
        // A busy system (all tests at once) may not tell at the first ask.
        let deadline = Instant::now() + Duration::from_secs(10);
        let (found, holders) = loop {
            let ask = Ask { fresh: vec![held.clone(), closed.clone()], unmade: vec![held.clone()], ..Ask::default() };
            let found = look(ask, HashMap::new());
            let holders: HashMap<PathBuf, Vec<u32>> = found.holders.iter().map(|(p, h)| (p.clone(), h.iter().map(|p| p.pid).collect())).collect();
            if holders[&held].contains(&me) || Instant::now() > deadline {
                break (found, holders);
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        assert!(holders[&held].contains(&me), "held open by this process: {holders:?}");
        assert!(!holders[&closed].contains(&me), "closed: nobody");
        assert!(found.created.iter().any(|(p, made)| *p == held && made.is_some()), "when it was made");
        assert!(found.written.contains_key(&me) && found.rates.is_empty(), "first asked: nothing to measure yet");

        std::thread::sleep(Duration::from_millis(250));
        for _ in 0..4 {
            writing.write_all(&chunk).unwrap();
        }
        writing.sync_all().unwrap();
        let again = look(Ask { fresh: vec![held.clone()], known: vec![me], ..Ask::default() }, found.written);
        let rate = again.rates.get(&me).copied();
        assert!(rate.is_some(), "measured the second time");
        // macOS counts what reaches the disk, maybe later.
        if !cfg!(target_os = "macos") {
            assert!(rate.unwrap() > 0.0, "it writes: {rate:?}");
        }
        drop(writing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A process asked again too soon to be measured keeps the rate shown
    /// before (the column does not flicker); one no longer asked loses it.
    #[gpui_kit::test]
    fn the_rate_stays_between_measurements(cx: &mut TestAppContext) {
        let activity = Activity::shared(Filter::default());
        let (panel, cx) = panel_window(cx, &activity);
        panel.update(cx, |p, cx| p.set_open(true, cx));
        let a = root().join("a.log");
        Activity::lock(&activity).take(&[file(&a, Kind::Modified, 10)], Instant::now(), SystemTime::now());
        panel.update(cx, |p, cx| p.refresh(cx));
        cx.run_until_parked();
        let writer = Process { pid: 4711, name: "schreiber.exe".into() };
        let measured = |rate: Option<f64>| Found {
            holders: vec![(a.clone(), vec![writer.clone()])],
            written: HashMap::from([(4711, (Instant::now(), 1000))]),
            rates: rate.map(|rate| HashMap::from([(4711, rate)])).unwrap_or_default(),
            ..Found::default()
        };
        panel.update(cx, |p, cx| p.found(measured(Some(2048.0)), cx));
        assert_eq!(cell(&panel, cx, 0, Col::Rate), super::rate_text(2048.0));
        assert_eq!(cell(&panel, cx, 0, Col::Process), "schreiber.exe");
        panel.update(cx, |p, cx| p.found(measured(None), cx));
        assert_eq!(cell(&panel, cx, 0, Col::Rate), super::rate_text(2048.0), "asked too soon: the rate stays");
        panel.update(cx, |p, cx| p.found(Found::default(), cx));
        assert_eq!(cell(&panel, cx, 0, Col::Rate), "", "no longer asked: none");
    }

    /// Paused, the table stands still: no new file, no round asking for
    /// processes, the rates as they were – also once their files would
    /// count as resting. Another panel sees it paused too. Resumed, it
    /// counts on, and the rates go.
    #[gpui_kit::test]
    fn pausing_stands_the_table_still(cx: &mut TestAppContext) {
        let activity = Activity::shared(Filter::default());
        let (panel, cx) = panel_window(cx, &activity);
        let other = cx.update(|window, cx| cx.new(|cx| ChangesPanel::new(activity.clone(), window, cx)));
        panel.update(cx, |p, cx| p.set_open(true, cx));
        let (a, b) = (root().join("a.log"), root().join("b.txt"));
        // Heard so long ago that it rests a moment from now.
        let margin = Duration::from_millis(400);
        let seen = Instant::now().checked_sub(super::FRESH - margin).unwrap_or_else(Instant::now);
        Activity::lock(&activity).take(&[file(&a, Kind::Modified, 10)], seen, SystemTime::now());
        panel.update(cx, |p, cx| p.refresh(cx));
        cx.run_until_parked();
        let writer = Process { pid: 4711, name: "schreiber.exe".into() };
        let found = Found {
            holders: vec![(a.clone(), vec![writer])],
            written: HashMap::from([(4711, (Instant::now(), 1000))]),
            rates: HashMap::from([(4711, 2048.0)]),
            ..Found::default()
        };
        panel.update(cx, |p, cx| p.found(found, cx));
        assert_eq!(cell(&panel, cx, 0, Col::Rate), super::rate_text(2048.0));

        // Paused while a round runs: what it finds is not taken.
        panel.update(cx, |p, cx| {
            p.refresh(cx);
            assert!(p.looking.is_some(), "a round runs");
            p.set_paused(true, cx);
            assert!(p.looking.is_none(), "dropped");
        });
        cx.run_until_parked();
        assert!(Activity::lock(&activity).log_paused());
        Activity::lock(&activity).take(&[file(&b, Kind::Modified, 1)], Instant::now(), SystemTime::now());
        while Instant::now() < seen + super::FRESH {
            std::thread::sleep(Duration::from_millis(5));
        }
        panel.update(cx, |p, cx| {
            p.refresh(cx);
            assert!(p.looking.is_none(), "no round while paused");
        });
        assert_eq!(paths(&panel, cx), std::slice::from_ref(&a), "nothing new");
        assert_eq!(cell(&panel, cx, 0, Col::Rate), super::rate_text(2048.0), "the rate as it was");
        other.update(cx, |p, cx| p.set_open(true, cx));
        assert!(other.read_with(cx, |p, _| p.frozen.is_some()), "paused for the other panel too");

        panel.update(cx, |p, cx| p.set_paused(false, cx));
        Activity::lock(&activity).take(&[file(&b, Kind::Modified, 1)], Instant::now(), SystemTime::now());
        panel.update(cx, |p, cx| p.refresh(cx));
        cx.run_until_parked();
        assert_eq!(cell(&panel, cx, 0, Col::Rate), "", "resumed: resting, no rate");
        let mut listed = paths(&panel, cx);
        listed.sort();
        assert_eq!(listed, [a, b], "counted on");
        other.update(cx, |p, cx| p.refresh(cx));
        assert!(other.read_with(cx, |p, _| p.frozen.is_none()));
    }

    /// A column title dragged before another moves its column there: its
    /// cells and its width go with it.
    #[gpui_kit::test]
    fn columns_are_dragged_by_their_titles(cx: &mut TestAppContext) {
        let activity = Activity::shared(Filter::default());
        let (panel, cx) = panel_window(cx, &activity);
        panel.update(cx, |p, cx| p.set_open(true, cx));
        let a = root().join("a.txt");
        Activity::lock(&activity).take(&[file(&a, Kind::Modified, 7)], Instant::now(), SystemTime::now());
        panel.update(cx, |p, cx| p.refresh(cx));
        cx.run_until_parked();
        let kind_ix = COLUMNS.iter().position(|&c| c == Col::Kind).unwrap();
        let head = |cx: &mut VisualTestContext, ix: usize| cx.debug_bounds(format!("changes-head-{ix}").leak()).expect("a title");
        // Made wider first, by its border.
        let (kind, next) = (head(cx, kind_ix), head(cx, kind_ix + 1));
        let border = point((kind.right() + next.left()) / 2., kind.center().y);
        cx.simulate_mouse_down(border, MouseButton::Left, Modifiers::none());
        for step in 1..=6 {
            cx.simulate_mouse_move(border + point(px(10. * step as f32), px(0.)), Some(MouseButton::Left), Modifiers::none());
        }
        cx.simulate_mouse_up(border + point(px(60.), px(0.)), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let kind_width = head(cx, kind_ix).size.width;
        assert!((kind_width - kind.size.width - px(60.)).abs() < px(2.), "wider: {:?} → {kind_width:?}", kind.size.width);
        let from = head(cx, kind_ix).center();
        let name = cx.debug_bounds("changes-head-0").unwrap();
        let to = point(name.left() + px(6.), name.center().y);
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        for step in 1..=10 {
            let at = point(from.x + (to.x - from.x) * (step as f32 / 10.), from.y);
            cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        }
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let first = panel.read_with(cx, |p, cx| p.table().read(cx).delegate().col(0));
        assert_eq!(first, Col::Kind, "moved to the front");
        assert_eq!(panel.read_with(cx, |p, cx| p.table().read(cx).delegate().col_ix(Col::Name)), 1);
        let label = panel.read_with(cx, |p, cx| p.table().read(cx).delegate().cell_label(0, 0, cx).map(|s| s.to_string()));
        assert_eq!(label.as_deref(), Some(super::kind_text(Kind::Modified)), "its cells with it");
        // Also once the table is made anew (each second).
        panel.update(cx, |p, cx| p.show(cx));
        cx.run_until_parked();
        let width = head(cx, 0).size.width;
        assert!((width - kind_width).abs() < px(2.), "its width with it: {kind_width:?} → {width:?}");
        let name_width = head(cx, 1).size.width;
        assert!((name_width - name.size.width).abs() < px(2.), "the name's its own: {:?} → {name_width:?}", name.size.width);
    }
}
