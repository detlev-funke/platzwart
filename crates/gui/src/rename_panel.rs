//! "Rename many": renames many entries at once (see
//! `platzwart_core::rename`) – replace a text, apply a template or a regular
//! expression, to the names or to the paths relative to the entries' common
//! folder.
//!
//! Three steps, shown in one table:
//! - **Preview**: every entry with its new name, folder and status, updated
//!   as the rule is typed; nothing happens on disk.
//! - **Apply**: only the entries that change, with a summary; "Rename now"
//!   carries it out (moving entries between folders where the path
//!   changes, removing folders left empty). Only while no row is red: the
//!   new names are checked against the disk again on the way in and right
//!   before renaming, and a name taken meanwhile sends it back.
//! - **Done**: what happened to each entry; "Next rule" goes on with the
//!   new names.
//!
//! Without a selection the panel takes the files the list shows (the
//! matches of a search, say) and follows them while in the preview.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableEvent, TableState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::rename::{self, Applied, Options, Planned, Rule, RuleError, Status};

use crate::value_filter::{self, Chosen, Popup};

dock_panel!(RenamePanel, "rename", tr!("Rename many"));

pub enum RenameEvent {
    /// Entries were renamed: what was done, for undo and to read the
    /// folders again.
    Applied(Applied),
}

impl EventEmitter<RenameEvent> for RenamePanel {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Replace,
    Template,
    Regex,
}

/// Where the panel is in its three steps.
enum Stage {
    Preview,
    /// About to rename: the table shows only what changes.
    Apply,
    /// Renamed: the table shows each entry's result.
    Done(Applied),
}

pub struct RenamePanel {
    entries: Vec<PathBuf>,
    find: Entity<InputState>,
    with: Entity<InputState>,
    mode: Mode,
    case_sensitive: bool,
    with_path: bool,
    /// The beginning all names share (what the rule sees of them).
    prefix: String,
    plan: Result<Vec<Planned>, RuleError>,
    stage: Stage,
    /// A thread planning anew (it looks on disk for every new name);
    /// meanwhile the plan as it was. A newer one replaces it.
    planning: Option<Task<()>>,
    /// A thread renaming, or planning right before it: what is asked
    /// meanwhile waits for it.
    busy: Option<Task<()>>,
    focus: FocusHandle,
    table: Entity<TableState<Preview>>,
    _subscriptions: Vec<Subscription>,
}

impl RenamePanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let find = cx.new(|cx| InputState::new(window, cx));
        let with = cx.new(|cx| InputState::new(window, cx));
        let replan = |this: &mut Self, _: &Entity<InputState>, event: &InputEvent, _: &mut Window, cx: &mut Context<Self>| {
            if let InputEvent::Change = event {
                this.replan(cx);
            }
        };
        let table = cx.new(|cx| TableState::new(Preview::default(), window, cx).row_selectable(false).col_selectable(false).col_movable(false));
        // Widths dragged stay when the sort order is changed (which reads the columns anew).
        let widths = cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
            if let TableEvent::ColumnWidthsChanged(widths) = event {
                table.update(cx, |t, _| t.delegate_mut().widths = widths.clone());
            }
        });
        let subscriptions = vec![cx.subscribe_in(&find, window, replan), cx.subscribe_in(&with, window, replan), widths];
        let panel = Self {
            entries: Vec::new(),
            find,
            with,
            mode: Mode::Replace,
            case_sensitive: false,
            with_path: false,
            prefix: String::new(),
            plan: Ok(Vec::new()),
            stage: Stage::Preview,
            planning: None,
            busy: None,
            focus: cx.focus_handle(),
            table,
            _subscriptions: subscriptions,
        };
        panel.set_placeholders(window, cx);
        panel
    }

    /// Rename these entries (when the panel is opened); the rule field gets
    /// the focus.
    pub fn set_entries(&mut self, entries: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_entries(entries, cx);
        let find = self.find.clone();
        window.focus(&find.focus_handle(cx), cx);
    }

    /// The selection or the list changed: take the new entries, unless a
    /// renaming is being confirmed or its result is shown.
    pub fn follow_entries(&mut self, entries: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Preview) || entries == self.entries {
            return;
        }
        self.entries = entries;
        // Other entries: their own filters.
        self.table.update(cx, |table, _| table.delegate_mut().clear_filters());
        self.replan(cx);
    }

    /// Whether it may take new entries (it is in the preview).
    pub fn is_previewing(&self) -> bool {
        matches!(self.stage, Stage::Preview)
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = mode;
        self.set_placeholders(window, cx);
        self.replan(cx);
    }

    fn set_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (find, with) = match self.mode {
            Mode::Replace => (tr!("Find"), tr!("Replace with")),
            Mode::Template => (tr!("Pattern, e.g. [Artist] - [Title].mp3"), tr!("New name, e.g. [Title] ([Artist]).mp3")),
            Mode::Regex => (tr!("Regular expression"), tr!("Replacement, $1 for the first group")),
        };
        self.find.update(cx, |input, cx| input.set_placeholder(find, window, cx));
        self.with.update(cx, |input, cx| input.set_placeholder(with, window, cx));
    }

    fn rule(&self, cx: &App) -> Rule {
        let find = self.find.read(cx).value().to_string();
        let with = self.with.read(cx).value().to_string();
        let case_sensitive = self.case_sensitive;
        match self.mode {
            Mode::Replace => Rule::Replace { find, with, case_sensitive },
            Mode::Template => Rule::Template { pattern: find, with, case_sensitive },
            Mode::Regex => Rule::Regex { pattern: find, with, case_sensitive },
        }
    }

    /// The rule or the entries changed: back to the preview, planned anew
    /// on a thread – it looks on disk for every new name, perhaps on the
    /// network; meanwhile the plan as it was.
    fn replan(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Preview) {
            self.set_stage(Stage::Preview, cx);
        }
        let options = Options { rule: self.rule(cx), with_path: self.with_path };
        let (entries, case_sensitive) = (self.entries.clone(), self.case_sensitive);
        let work = cx.background_executor().spawn(async move {
            let prefix = rename::common_prefix(&rename::texts(&entries, options.with_path), case_sensitive);
            (rename::plan(&entries, &options), prefix)
        });
        self.planning = Some(cx.spawn(async move |this, cx| {
            let (plan, prefix) = work.await;
            this.update(cx, |this, cx| {
                this.planning = None;
                this.plan = plan;
                this.prefix = prefix;
                this.set_stage(Stage::Preview, cx);
            })
            .ok();
        }));
    }

    /// Whether a thread plans or renames now (tests).
    #[cfg(test)]
    fn working(&self) -> bool {
        self.planning.is_some() || self.busy.is_some()
    }

    /// Into a step: the table shows its rows.
    fn set_stage(&mut self, stage: Stage, cx: &mut Context<Self>) {
        self.stage = stage;
        let rows = self.preview_rows();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_rows(rows);
            cx.notify();
        });
        cx.notify();
    }

    /// The beginning all names share goes into both fields, ready to be
    /// changed at the end of the new one.
    fn take_prefix(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prefix = self.prefix.clone();
        self.find.update(cx, |input, cx| input.set_value(prefix.clone(), window, cx));
        self.with.update(cx, |input, cx| {
            input.set_value(prefix, window, cx);
            input.focus(window, cx);
        });
        self.replan(cx);
    }

    /// Plans again from what is on disk now – a name may have been taken
    /// since the rule was typed –, on a thread. Then, if no row is red
    /// (taken, twice or not valid), `then`; else the preview shows them,
    /// and "Apply" stays off.
    fn recheck(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        let options = Options { rule: self.rule(cx), with_path: self.with_path };
        let entries = self.entries.clone();
        // A plan still being made is older.
        self.planning = None;
        let work = cx.background_executor().spawn(async move { rename::plan(&entries, &options) });
        self.busy = Some(cx.spawn(async move |this, cx| {
            let plan = work.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                this.plan = plan;
                let clear = matches!(&this.plan, Ok(plan) if !plan.iter().any(|p| matches!(p.status, Status::Conflict | Status::Invalid)));
                if clear {
                    then(this, cx);
                } else {
                    this.set_stage(Stage::Preview, cx);
                }
            })
            .ok();
        }));
    }

    /// "Apply …": into the last step, if every new name is still free.
    fn enter_apply(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_none() {
            self.recheck(cx, |this, cx| this.set_stage(Stage::Apply, cx));
        }
    }

    /// "Rename now": if every new name is still free, renamed on a thread
    /// (many, perhaps on the network, take a while).
    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.recheck(cx, |this, cx| {
            let Ok(plan) = this.plan.clone() else { return };
            let work = cx.background_executor().spawn(async move { rename::apply(&plan) });
            this.busy = Some(cx.spawn(async move |this, cx| {
                let applied = work.await;
                this.update(cx, |this, cx| {
                    this.busy = None;
                    cx.emit(RenameEvent::Applied(applied.clone()));
                    this.set_stage(Stage::Done(applied), cx);
                })
                .ok();
            }));
        });
    }

    /// The entries whose new name was taken go there anyway, under a free
    /// name with a number (on a thread); for undo, as a renaming of their own.
    fn place_numbered(&mut self, cx: &mut Context<Self>) {
        let Stage::Done(applied) = &self.stage else { return };
        if self.busy.is_some() {
            return;
        }
        let taken = applied.taken.clone();
        let work = cx.background_executor().spawn(async move { rename::place_numbered(&taken) });
        self.busy = Some(cx.spawn(async move |this, cx| {
            let placed = work.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                if !placed.is_empty() {
                    cx.emit(RenameEvent::Applied(Applied { moved: placed.clone(), ..Default::default() }));
                }
                let Stage::Done(applied) = &mut this.stage else { return };
                applied.taken.retain(|(from, _)| !placed.iter().any(|(moved, _)| moved == from));
                applied.moved.extend(placed);
                let rows = this.preview_rows();
                this.table.update(cx, |table, cx| {
                    table.delegate_mut().set_rows(rows);
                    cx.notify();
                });
                cx.notify();
            })
            .ok();
        }));
    }

    /// After renaming: go on with the new names.
    fn next_rule(&mut self, cx: &mut Context<Self>) {
        if let Stage::Done(applied) = &self.stage {
            for entry in &mut self.entries {
                if let Some((_, to)) = applied.moved.iter().find(|(from, _)| from == entry) {
                    *entry = to.clone();
                }
            }
        }
        self.replan(cx);
    }

    /// The rows the table shows in this step, in the entries' order: all in
    /// the preview, then only what changes.
    fn preview_rows(&self) -> Vec<PreviewRow> {
        let Ok(plan) = &self.plan else { return Vec::new() };
        let root = rename::common_root(&self.entries);
        let shown = |item: &&Planned| matches!(self.stage, Stage::Preview) || item.status == Status::Rename;
        plan.iter()
            .filter(shown)
            .map(|item| {
                let status = match (&self.stage, &item.status) {
                    (Stage::Done(applied), _) => match applied.errors.iter().find(|(from, _)| *from == item.from) {
                        Some((_, err)) => RowStatus::Failed(err.clone()),
                        // Taken meanwhile: left where it was, nothing replaced.
                        None if applied.taken.iter().any(|(from, _)| *from == item.from) => RowStatus::Conflict,
                        None => RowStatus::Renamed,
                    },
                    (_, Status::Unchanged) => RowStatus::Unchanged,
                    (_, Status::Rename) => RowStatus::Rename,
                    (_, Status::Conflict) => RowStatus::Conflict,
                    (_, Status::Invalid) => RowStatus::Invalid,
                };
                let folder = item.from.parent().and_then(|p| p.strip_prefix(&root).ok()).map(|p| p.display().to_string()).unwrap_or_default();
                PreviewRow { old: item.old_text.clone(), new: item.new_text.clone(), folder, status }
            })
            .collect()
    }
}

/// What became of an entry, or will.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum RowStatus {
    Unchanged,
    Rename,
    Conflict,
    Invalid,
    Renamed,
    Failed(String),
}

impl RowStatus {
    fn text(&self) -> String {
        match self {
            RowStatus::Unchanged => String::new(),
            RowStatus::Rename => tr!("will be renamed").to_string(),
            RowStatus::Conflict => tr!("exists already").to_string(),
            RowStatus::Invalid => tr!("not a valid name").to_string(),
            RowStatus::Renamed => tr!("renamed").to_string(),
            RowStatus::Failed(err) => err.clone(),
        }
    }

    fn color(&self, cx: &App) -> Hsla {
        let theme = cx.theme();
        match self {
            RowStatus::Unchanged => theme.muted_foreground,
            RowStatus::Rename => theme.foreground,
            RowStatus::Renamed => theme.success,
            RowStatus::Conflict | RowStatus::Invalid | RowStatus::Failed(_) => theme.danger,
        }
    }
}

struct PreviewRow {
    old: String,
    new: String,
    folder: String,
    status: RowStatus,
}

/// The table's columns: current name, new name, folder, status.
const COLUMNS: usize = 4;

/// What each column's value filter compares: the names by their first
/// letter, an empty folder or status as "–".
fn values_of(row: &PreviewRow) -> [String; COLUMNS] {
    [
        value_filter::first_letter(&row.old),
        value_filter::first_letter(&row.new),
        value_filter::or_dash(row.folder.as_str()),
        value_filter::or_dash(row.status.text()),
    ]
}

/// Whether a row's values hold one of those chosen for each column filtered.
fn passes(values: &[String; COLUMNS], filters: &HashMap<usize, HashSet<String>>) -> bool {
    filters.iter().all(|(&col, chosen)| chosen.contains(&values[col]))
}

/// Opens the value filter of column `col` at `at`: open at once, the values
/// of the rows the other columns' filters let through counted – on a
/// thread for many entries.
fn open_filter(table: &mut TableState<Preview>, col: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<TableState<Preview>>) {
    fn slot(table: &mut TableState<Preview>) -> &mut Option<Popup<usize>> {
        &mut table.delegate_mut().popup
    }
    let preview = table.delegate();
    let chosen = preview.filters.get(&col).cloned();
    let values = preview.values.clone();
    let mut others = preview.filters.clone();
    others.remove(&col);
    let apply = |table: &mut TableState<Preview>, col, chosen, cx: &mut Context<TableState<Preview>>| {
        table.delegate_mut().set_filter(col, chosen);
        table.refresh(cx);
        cx.notify();
    };
    let mut popup = Popup::open(col, Preview::title(col), chosen, at, slot, apply, window, cx);
    let on_thread = values.len() >= value_filter::THREAD_FROM;
    let count = move || value_filter::count(values.iter().filter(|row| passes(row, &others)).map(|row| row[col].clone()));
    popup.count(on_thread, count, |counts| counts, cx);
    table.delegate_mut().popup = Some(popup);
    cx.notify();
}

/// The table under the rule: like the Files panel's, a column's border drags
/// it wider and a click on its title sorts by it; a right-click on a title
/// opens the column's value filter.
#[derive(Default)]
struct Preview {
    rows: Vec<PreviewRow>,
    /// Each row's values, as the value filters compare them (shared with
    /// the thread that counts them).
    values: Arc<Vec<[String; COLUMNS]>>,
    /// The values each filtered column is narrowed to; they stay while the
    /// rule is typed, new entries start without.
    filters: HashMap<usize, HashSet<String>>,
    /// The value filter open, if any.
    popup: Option<Popup<usize>>,
    /// Indexes into `rows`, in the order shown – those the filters let through.
    order: Vec<usize>,
    /// Sorted by this column (and whether the other way round); none: in
    /// the entries' own order, the one [#] numbers them in.
    sort: Option<(usize, bool)>,
    /// What the column borders were dragged to (empty: as they start).
    widths: Vec<Pixels>,
    /// How wide texts are drawn here (fitting a column to its content).
    measure: crate::column_fit::Measure,
}

impl Preview {
    fn set_rows(&mut self, rows: Vec<PreviewRow>) {
        self.values = Arc::new(rows.iter().map(values_of).collect());
        self.rows = rows;
        self.sort_rows();
    }

    /// Other entries: no column filtered any more.
    fn clear_filters(&mut self) {
        self.filters.clear();
        self.popup = None;
        self.sort_rows();
    }

    fn set_filter(&mut self, col: usize, chosen: Chosen) {
        match chosen {
            Some(chosen) => self.filters.insert(col, chosen),
            None => self.filters.remove(&col),
        };
        self.sort_rows();
    }

    /// How many rows the filters let through, of how many (`None`: not
    /// filtered).
    fn filtered(&self) -> Option<(usize, usize)> {
        (!self.filters.is_empty()).then_some((self.order.len(), self.rows.len()))
    }

    fn sort_rows(&mut self) {
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        if let Some((col, descending)) = self.sort {
            let key = |row: &PreviewRow| match col {
                0 => (RowStatus::Unchanged, row.old.to_lowercase()),
                1 => (RowStatus::Unchanged, row.new.to_lowercase()),
                2 => (RowStatus::Unchanged, row.folder.to_lowercase()),
                _ => (row.status.clone(), String::new()),
            };
            let keys: Vec<_> = self.rows.iter().map(key).collect();
            // Stable both ways: equal rows keep the entries' order.
            order.sort_by(|&a, &b| if descending { keys[b].cmp(&keys[a]) } else { keys[a].cmp(&keys[b]) });
        }
        if !self.filters.is_empty() {
            let values = &self.values;
            order.retain(|&ix| values.get(ix).is_some_and(|row| passes(row, &self.filters)));
        }
        self.order = order;
    }

    /// A click on a column title: sorted by it, then the other way round,
    /// then back in the entries' own order.
    fn sort_by(&mut self, col: usize) {
        self.sort = match self.sort {
            Some((sorted, false)) if sorted == col => Some((col, true)),
            Some((sorted, true)) if sorted == col => None,
            _ => Some((col, false)),
        };
        self.sort_rows();
    }

    fn row(&self, row_ix: usize) -> Option<&PreviewRow> {
        self.order.get(row_ix).and_then(|&ix| self.rows.get(ix))
    }

    fn title(col_ix: usize) -> &'static str {
        match col_ix {
            0 => tr!("Current name"),
            1 => tr!("New name"),
            2 => tr!("Folder"),
            _ => tr!("Status"),
        }
    }

    fn text(&self, row_ix: usize, col_ix: usize) -> String {
        let Some(row) = self.row(row_ix) else { return String::new() };
        match col_ix {
            0 => row.old.clone(),
            1 => row.new.clone(),
            2 => row.folder.clone(),
            _ => row.status.text(),
        }
    }
}

impl TableDelegate for Preview {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS
    }

    fn rows_count(&self, _: &App) -> usize {
        self.order.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let (key, width) = [("old", 280.), ("new", 280.), ("folder", 180.), ("status", 140.)][col_ix.min(COLUMNS - 1)];
        let width = self.widths.get(col_ix).copied().unwrap_or(px(width));
        let column = Column::new(key, Self::title(col_ix)).width(width);
        // Only the sorted column shows an arrow.
        match self.sort {
            Some((col, false)) if col == col_ix => column.ascending(),
            Some((col, true)) if col == col_ix => column.descending(),
            _ => column,
        }
    }

    /// The whole title sorts on click; a right-click opens the column's
    /// value filter. A filtered column shows a funnel.
    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let filtered = self.filters.contains_key(&col_ix);
        let open = self.popup.as_ref().is_some_and(|popup| popup.key == col_ix);
        let primary = cx.theme().primary;
        h_flex()
            .id(("rename-head", col_ix))
            .debug_selector(move || format!("rename-head-{col_ix}"))
            .size_full()
            .gap_1()
            .cursor_pointer()
            .when(open, |this| this.text_color(primary))
            .child(Self::title(col_ix))
            .when(filtered, |this| this.child(Icon::new(IconName::Funnel).xsmall().text_color(primary)))
            .on_click(cx.listener(move |table, _: &ClickEvent, _, cx| {
                table.delegate_mut().sort_by(col_ix);
                table.refresh(cx);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    open_filter(table, col_ix, event.position, window, cx);
                }),
            )
    }

    /// The value filter open, over everything.
    fn render_header(&mut self, _: &mut Window, _: &mut Context<TableState<Self>>) -> Stateful<Div> {
        div().id("header").children(self.popup.as_ref().map(|popup| popup.render()))
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        self.sort = match sort {
            ColumnSort::Default => None,
            ColumnSort::Ascending => Some((col_ix, false)),
            ColumnSort::Descending => Some((col_ix, true)),
        };
        self.sort_rows();
        cx.notify();
    }

    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        // Without separator lines the rows draw theirs invisible.
        div().id(("rename-row", row_ix)).when(!crate::lines::enabled(cx), |row| row.border_color(transparent_black()))
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        if col_ix == 0 {
            self.measure.remember(window);
        }
        let color = match (col_ix, self.row(row_ix)) {
            (1 | 3, Some(row)) => row.status.color(cx),
            _ => cx.theme().muted_foreground,
        };
        div()
            .w_full()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_color(color)
            .when(col_ix == 3, |cell| cell.text_xs())
            .debug_selector(move || format!("rename-cell-{row_ix}-{col_ix}"))
            .child(self.text(row_ix, col_ix))
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.text(row_ix, col_ix).into())
    }

    /// Double-click on the border after a title: as wide as the widest of
    /// all its cells (the status in the smaller type) and its title.
    fn fit_column(&mut self, col_ix: usize, window: &mut Window, _: &mut Context<TableState<Self>>) -> Option<Pixels> {
        let size = (col_ix == 3).then_some(0.75);
        let cells = (0..self.order.len()).map(|row_ix| self.measure.styled(&self.text(row_ix, col_ix), size, false, window));
        let mut title = self.measure.text(Self::title(col_ix), window);
        if self.sort.is_some_and(|(col, _)| col == col_ix) {
            title += self.measure.sort_arrow(window);
        }
        crate::column_fit::widest(cells.chain([title]))
    }
}


impl Focusable for RenamePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RenamePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        if self.entries.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(tr!("Select files or folders – or search for them – to rename them here."))
                .into_any_element();
        }

        let mode_button = |id: &'static str, label: &'static str, mode: Mode| {
            Button::new(id)
                .small()
                .label(label)
                .selected(self.mode == mode)
                .on_click(cx.listener(move |this, _, window, cx| this.set_mode(mode, window, cx)))
        };
        let hint = match self.mode {
            Mode::Replace => tr!("Replaces the text everywhere in the names."),
            Mode::Template => tr!("[Name] matches any text, * too, ? one character; use the names again in the new name. [#] numbers the entries, [###] with leading zeros."),
            Mode::Regex => tr!("Regular expression; in the replacement $1, $2 … or ${name} insert groups."),
        };
        let (renamed, problems, moved, error) = match &self.plan {
            Ok(plan) => (
                plan.iter().filter(|p| p.status == Status::Rename).count(),
                plan.iter().filter(|p| matches!(p.status, Status::Conflict | Status::Invalid)).count(),
                plan.iter().filter(|p| p.status == Status::Rename && p.from.parent() != p.to.parent()).count(),
                None,
            ),
            Err(err) => (0, 0, 0, Some(err.to_string())),
        };
        let root = rename::common_root(&self.entries);
        let total = self.entries.len();

        // The line under the table: what this step will do, and its buttons.
        let (summary, summary_color, buttons) = match &self.stage {
            Stage::Preview => {
                let summary = match &error {
                    Some(error) => error.clone(),
                    None if problems > 0 => tr!(
                        "{renamed} of {total} will be renamed · {problems} cannot be",
                        renamed = renamed,
                        total = total,
                        problems = problems
                    ),
                    None => tr!("{renamed} of {total} will be renamed", renamed = renamed, total = total),
                };
                let color = if error.is_some() || problems > 0 { theme.danger } else { theme.muted_foreground };
                // A red row (name taken, twice, not valid) holds it all back.
                let apply = Button::new("rename-to-apply")
                    .primary()
                    .label(tr!("Apply …"))
                    .disabled(renamed == 0 || problems > 0 || self.busy.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.enter_apply(cx)));
                (summary, color, vec![apply.into_any_element()])
            }
            Stage::Apply => {
                let summary = if moved > 0 {
                    tr!(
                        "Renames {renamed} entries, {moved} of them into another folder; folders left empty are removed. Undo with Ctrl+Z.",
                        renamed = renamed,
                        moved = moved
                    )
                } else {
                    tr!("Renames {renamed} entries. Undo with Ctrl+Z.", renamed = renamed)
                };
                let back = Button::new("rename-back").label(tr!("Back")).on_click(cx.listener(|this, _, _, cx| this.set_stage(Stage::Preview, cx)));
                let now = Button::new("rename-now")
                    .primary()
                    .label(tr!("Rename now"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.apply(cx)));
                (summary, theme.foreground, vec![back.into_any_element(), now.into_any_element()])
            }
            Stage::Done(applied) => {
                let failed = applied.errors.len() + applied.taken.len();
                let summary = if failed == 0 {
                    trn!(applied.moved.len(), "{n} entry renamed", "{n} entries renamed")
                } else {
                    tr!("{done} renamed, {failed} failed", done = applied.moved.len(), failed = failed)
                };
                let color = if failed == 0 { theme.success } else { theme.danger };
                let mut buttons = Vec::new();
                // Names taken meanwhile: there anyway, with a number.
                if !applied.taken.is_empty() {
                    buttons.push(
                        Button::new("rename-numbered")
                            .label(tr!("Place with a number"))
                            .on_click(cx.listener(|this, _, _, cx| this.place_numbered(cx)))
                            .into_any_element(),
                    );
                }
                let next = Button::new("rename-next").primary().label(tr!("Next rule")).on_click(cx.listener(|this, _, _, cx| this.next_rule(cx)));
                buttons.push(next.into_any_element());
                (summary, color, buttons)
            }
        };

        // Filtered by a column's values: how many rows are shown.
        let summary = match self.table.read(cx).delegate().filtered() {
            Some((shown, total)) => format!("{summary} · {}", tr!("{n} of {total} shown", n = shown, total = total)),
            None => summary,
        };
        let editing = matches!(self.stage, Stage::Preview);
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(mode_button("mode-replace", tr!("Replace text"), Mode::Replace))
                    .child(mode_button("mode-template", tr!("Template"), Mode::Template))
                    .child(mode_button("mode-regex", tr!("Regular expression"), Mode::Regex))
                    .child(div().w_4())
                    .child(
                        Checkbox::new("rename-case")
                            .label(tr!("Match case"))
                            .checked(self.case_sensitive)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.case_sensitive = *checked;
                                this.replan(cx);
                            })),
                    )
                    .child(
                        Checkbox::new("rename-path")
                            .label(tr!("Include the path below {root}", root = root.display()))
                            .checked(self.with_path)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.with_path = *checked;
                                this.replan(cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(self.mode == Mode::Replace, |row| {
                        row.child(
                            div().debug_selector(|| "rename-prefix".into()).child(
                                Button::new("rename-prefix")
                                    .small()
                                    .ghost()
                                    .icon(IconName::TextCursorInput)
                                    .tooltip(tr!("The beginning all names share, into both fields"))
                                    .disabled(!editing || self.prefix.is_empty())
                                    .on_click(cx.listener(|this, _, window, cx| this.take_prefix(window, cx))),
                            ),
                        )
                    })
                    .child(div().flex_1().child(Input::new(&self.find).disabled(!editing)))
                    .child(Icon::new(IconName::ArrowRight).small().text_color(theme.muted_foreground))
                    .child(div().flex_1().child(Input::new(&self.with).disabled(!editing))),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(hint))
            .child(
                crate::tables::table(&self.table, cx).flex_1().min_h(px(0.)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().text_sm().text_color(summary_color).child(summary))
                    .children(buttons),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::RenamePanel;
    use gpui_kit::{Modifiers, MouseButton, TestAppContext, point, px, size};

    /// The cells of every row start and end where their column's head does,
    /// however long the names are (rendered in a window that is never shown).
    #[gpui_kit::test]
    fn columns_line_up(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-rename-columns-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Unterordner")).unwrap();
        let entries = vec![
            dir.join("a.txt"),
            dir.join("Unterordner").join("ein ziemlich langer Dateiname mit sehr vielen Wörtern darin.txt"),
            dir.join("mittel lang.txt"),
        ];
        for entry in &entries {
            std::fs::write(entry, "").unwrap();
        }
        let (panel, cx) = cx.add_window_view(RenamePanel::new);
        panel.update_in(cx, |panel, window, cx| panel.set_entries(entries.clone(), window, cx));
        cx.simulate_resize(size(px(900.), px(600.)));
        cx.run_until_parked();

        for column in 0..4 {
            let head = cx.debug_bounds(["rename-head-0", "rename-head-1", "rename-head-2", "rename-head-3"][column]).expect("head drawn");
            for row in 0..entries.len() {
                let selector: &'static str = Box::leak(format!("rename-cell-{row}-{column}").into_boxed_str());
                let cell = cx.debug_bounds(selector).expect("cell drawn");
                assert_eq!((cell.origin.x, cell.size.width), (head.origin.x, head.size.width), "row {row}, column {column}");
            }
        }
        // Drawn as every table is (see `crate::tables`).
        let top = |cx: &mut gpui_kit::VisualTestContext, row: usize| cx.debug_bounds(["rename-cell-0-0", "rename-cell-1-0"][row]).expect("cell drawn").top();
        let pitch = top(cx, 1) - top(cx, 0);
        cx.update(|window, cx| {
            let text = panel.read(cx).table.read(cx).delegate().measure.text_size(window);
            crate::tables::assert_drawn_alike("the rename list", text, pitch, window, cx);
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A right-click on a column's title opens its value filter – here the
    /// status, with how many rows have each. Checked, the table shows only
    /// those rows at once and the line below says how many; the filter
    /// stays while the rule is typed on, other entries start without.
    #[gpui_kit::test]
    fn the_value_filter_narrows_the_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-rename-filter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let entries = vec![dir.join("alt-a.txt"), dir.join("alt-b.txt"), dir.join("neu.txt")];
        for entry in &entries {
            std::fs::write(entry, "").unwrap();
        }
        let (panel, cx) = cx.add_window_view(RenamePanel::new);
        panel.update_in(cx, |panel, window, cx| panel.set_entries(entries.clone(), window, cx));
        cx.simulate_resize(size(px(1000.), px(600.)));
        cx.run_until_parked();
        cx.simulate_input("alt-");
        cx.run_until_parked();
        let table = panel.read_with(cx, |panel, _| panel.table.clone());
        let shown = |cx: &mut gpui_kit::VisualTestContext| {
            table.read_with(cx, |t, _| (0..t.delegate().order.len()).map(|row| t.delegate().text(row, 0)).collect::<Vec<_>>())
        };
        assert_eq!(shown(cx), ["alt-a.txt", "alt-b.txt", "neu.txt"]);

        let head = cx.debug_bounds("rename-head-3").expect("the status's title");
        cx.simulate_mouse_down(head.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(head.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        let filter = table.read_with(cx, |t, _| t.delegate().popup.as_ref().map(|p| p.filter().clone())).expect("open");
        let renamed = tr!("will be renamed").to_string();
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [(renamed, 2), ("–".to_string(), 1)]);

        let row = cx.debug_bounds("value-filter-row-1").expect("the unchanged ones");
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(shown(cx), ["neu.txt"], "live");
        assert_eq!(table.read_with(cx, |t, _| t.delegate().filtered()), Some((1, 3)));

        cx.simulate_keystrokes("escape");
        assert!(table.read_with(cx, |t, _| t.delegate().popup.is_none()), "closed");
        // The rule changes no name any more: all unchanged, all shown.
        panel.update_in(cx, |panel, window, cx| {
            panel.find.update(cx, |input, cx| input.set_value("zzz", window, cx));
            // Set by hand, the field tells no change.
            panel.replan(cx);
        });
        cx.run_until_parked();
        assert_eq!(shown(cx), ["alt-a.txt", "alt-b.txt", "neu.txt"], "the filter stays with the new rule");
        assert_eq!(table.read_with(cx, |t, _| t.delegate().filtered()), Some((3, 3)));

        panel.update(cx, |panel, cx| panel.follow_entries(entries[..2].to_vec(), cx));
        cx.run_until_parked();
        assert_eq!(table.read_with(cx, |t, _| t.delegate().filtered()), None, "other entries: unfiltered");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Many rows' values are counted on a thread ("Loading …" meanwhile),
    /// a few right away; names are offered by their first letter.
    #[gpui_kit::test]
    fn many_rows_are_counted_on_a_thread(cx: &mut TestAppContext) {
        use super::{Preview, PreviewRow, RowStatus, open_filter};
        use gpui_kit::component::table::{DataTable, TableState};
        use gpui_kit::{AppContext as _, Entity, ParentElement as _, Styled as _};
        struct Host(Entity<TableState<Preview>>);
        impl gpui_kit::Render for Host {
            fn render(&mut self, _: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Self>) -> impl gpui_kit::IntoElement {
                gpui_kit::div().size_full().child(DataTable::new(&self.0))
            }
        }
        cx.update(gpui_kit::init);
        let row = |n: usize| PreviewRow { old: format!("datei{n}.txt"), new: format!("bild{n}.txt"), folder: String::new(), status: RowStatus::Rename };
        let (host, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| TableState::new(Preview::default(), window, cx));
            table.update(cx, |t, _| t.delegate_mut().set_rows((0..crate::value_filter::THREAD_FROM).map(row).collect()));
            Host(table)
        });
        cx.run_until_parked();
        let table = host.read_with(cx, |h, _| h.0.clone());
        let open = |cx: &mut gpui_kit::VisualTestContext, col: usize| {
            table.update_in(cx, |t, window, cx| open_filter(t, col, point(px(40.), px(10.)), window, cx));
            table.read_with(cx, |t, _| t.delegate().popup.as_ref().map(|p| p.filter().clone())).expect("open at once")
        };
        let filter = open(cx, 1);
        assert!(filter.read_with(cx, |f, cx| f.is_counting(cx)), "counting on a thread");
        cx.run_until_parked();
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [("B".to_string(), crate::value_filter::THREAD_FROM)]);

        table.update(cx, |t, _| t.delegate_mut().set_rows((0..3).map(row).collect()));
        let filter = open(cx, 0);
        assert!(!filter.read_with(cx, |f, cx| f.is_counting(cx)), "a few: counted right away");
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)), [("D".to_string(), 3)]);
    }

    /// A click on a column's title sorts by it, again the other way round,
    /// a third time back in the entries' order; the border between two
    /// titles drags a column wider, and the width stays (in a window never
    /// shown).
    #[gpui_kit::test]
    fn the_table_sorts_and_resizes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-rename-sort-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let entries = vec![dir.join("b.txt"), dir.join("a.txt"), dir.join("c.txt")];
        let (panel, cx) = cx.add_window_view(RenamePanel::new);
        panel.update_in(cx, |panel, window, cx| panel.set_entries(entries.clone(), window, cx));
        cx.simulate_resize(size(px(1000.), px(600.)));
        cx.run_until_parked();
        let table = panel.read_with(cx, |panel, _| panel.table.clone());
        let shown = |cx: &mut gpui_kit::VisualTestContext| {
            table.read_with(cx, |t, _| (0..t.delegate().order.len()).map(|row| t.delegate().text(row, 0)).collect::<Vec<_>>())
        };
        let click_head = |cx: &mut gpui_kit::VisualTestContext| {
            let head = cx.debug_bounds("rename-head-0").expect("head drawn");
            cx.simulate_click(head.center(), Modifiers::none());
            cx.run_until_parked();
        };
        assert_eq!(shown(cx), ["b.txt", "a.txt", "c.txt"], "the entries' order");
        click_head(cx);
        assert_eq!(shown(cx), ["a.txt", "b.txt", "c.txt"], "sorted by the current name");
        click_head(cx);
        assert_eq!(shown(cx), ["c.txt", "b.txt", "a.txt"], "the other way round");
        click_head(cx);
        assert_eq!(shown(cx), ["b.txt", "a.txt", "c.txt"], "the entries' order again");
        assert_eq!(cx.debug_bounds("rename-cell-0-0").map(|_| ()), Some(()), "cells drawn");

        let first = cx.debug_bounds("rename-head-0").unwrap();
        let second = cx.debug_bounds("rename-head-1").unwrap();
        let border = point((first.right() + second.left()) / 2., first.center().y);
        cx.simulate_mouse_down(border, MouseButton::Left, Modifiers::none());
        for step in 1..=10 {
            cx.simulate_mouse_move(border + point(px(10. * step as f32), px(0.)), Some(MouseButton::Left), Modifiers::none());
        }
        cx.simulate_mouse_up(border + point(px(100.), px(0.)), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let wider = cx.debug_bounds("rename-head-0").unwrap().size.width;
        assert!((wider - first.size.width - px(100.)).abs() < px(2.), "dragged 100 px wider: {:?} → {wider:?}", first.size.width);
        assert_eq!(shown(cx), ["b.txt", "a.txt", "c.txt"], "dragging the border does not sort");
        // The cells tell the column's width (its title shares it with the sort arrow).
        let cell = cx.debug_bounds("rename-cell-0-0").unwrap().size.width;
        click_head(cx);
        assert_eq!(cx.debug_bounds("rename-cell-0-0").unwrap().size.width, cell, "the width stays when sorted");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A double-click on the border after a title makes the column just as
    /// wide as its longest name (in a window never shown).
    #[gpui_kit::test]
    fn a_double_click_fits_a_column(cx: &mut TestAppContext) {
        use gpui_kit::{MouseDownEvent, MouseUpEvent};
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-rename-fit-{}", std::process::id()));
        let long = "ein ziemlich langer Dateiname, länger als die Spalte breit ist, mit Wörtern.txt";
        let entries = vec![dir.join("a.txt"), dir.join(long)];
        let (panel, cx) = cx.add_window_view(RenamePanel::new);
        panel.update_in(cx, |panel, window, cx| panel.set_entries(entries.clone(), window, cx));
        cx.simulate_resize(size(px(1600.), px(600.)));
        cx.run_until_parked();
        let before = cx.debug_bounds("rename-cell-0-0").unwrap().size.width;

        // The next title starts a cell padding (8 px) after the border.
        let next = cx.debug_bounds("rename-head-1").unwrap();
        let border = point(next.left() - px(8.), next.center().y);
        for click_count in 1..=2 {
            cx.simulate_event(MouseDownEvent { position: border, button: MouseButton::Left, modifiers: Modifiers::none(), click_count, first_mouse: false });
            cx.simulate_event(MouseUpEvent { position: border, button: MouseButton::Left, modifiers: Modifiers::none(), click_count });
        }
        cx.run_until_parked();
        let table = panel.read_with(cx, |panel, _| panel.table.clone());
        let needed = table.update_in(cx, |t, window, _| t.delegate().measure.text(long, window));
        let after = cx.debug_bounds("rename-cell-0-0").unwrap().size.width;
        assert!(after > before, "wider: {before:?} → {after:?}");
        assert!((after - needed).abs() <= px(1.), "as wide as the long name: {after:?} for {needed:?}");
    }

    /// A new name taken after the rule was typed is found on the way to
    /// "Apply" and again right before renaming: the row turns red, the
    /// panel stays in the preview and nothing is renamed or replaced.
    #[gpui_kit::test]
    fn a_name_taken_meanwhile_holds_it_back(cx: &mut TestAppContext) {
        use super::Stage;
        use platzwart_core::rename::Status;
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-rename-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("alt.md"), "alt").unwrap();
        let (panel, cx) = cx.add_window_view(RenamePanel::new);
        panel.update_in(cx, |panel, window, cx| {
            panel.set_entries(vec![dir.join("alt.md")], window, cx);
            panel.find.update(cx, |input, cx| input.set_value("alt", window, cx));
            panel.with.update(cx, |input, cx| input.set_value("neu", window, cx));
            panel.replan(cx);
        });
        let state = |cx: &mut gpui_kit::VisualTestContext| {
            panel.read_with(cx, |p, _| {
                let status = p.plan.as_ref().ok().and_then(|plan| plan.first()).map(|p| p.status.clone());
                (matches!(p.stage, Stage::Apply), status)
            })
        };
        // Planned on a thread: not yet, then.
        assert!(panel.read_with(cx, |p, _| p.working()));
        assert_eq!(state(cx), (false, None), "the plan as it was meanwhile (none yet)");
        cx.run_until_parked();
        assert_eq!(state(cx), (false, Some(Status::Rename)), "neu.md is free while typing");

        std::fs::write(dir.join("neu.md"), "fremd").unwrap();
        panel.update(cx, |panel, cx| panel.enter_apply(cx));
        cx.run_until_parked();
        assert_eq!(state(cx), (false, Some(Status::Conflict)), "taken meanwhile: red, still the preview");

        std::fs::remove_file(dir.join("neu.md")).unwrap();
        panel.update(cx, |panel, cx| panel.enter_apply(cx));
        cx.run_until_parked();
        assert_eq!(state(cx), (true, Some(Status::Rename)), "free again: on to Apply");

        std::fs::write(dir.join("neu.md"), "fremd").unwrap();
        panel.update(cx, |panel, cx| panel.apply(cx));
        cx.run_until_parked();
        assert_eq!(state(cx), (false, Some(Status::Conflict)), "taken right before renaming");
        assert_eq!(std::fs::read_to_string(dir.join("neu.md")).unwrap(), "fremd", "nothing replaced");
        assert!(dir.join("alt.md").exists(), "nothing renamed");

        // Free: renamed on a thread – the window does not wait for it.
        std::fs::remove_file(dir.join("neu.md")).unwrap();
        panel.update(cx, |panel, cx| panel.apply(cx));
        assert!(dir.join("alt.md").exists() && panel.read_with(cx, |p, _| p.working()), "not yet");
        cx.run_until_parked();
        assert!(dir.join("neu.md").exists() && !dir.join("alt.md").exists(), "renamed");
        assert!(panel.read_with(cx, |p, _| matches!(&p.stage, Stage::Done(applied) if applied.moved.len() == 1)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The small button left of the search field puts the beginning all
    /// names share into both fields; typing goes on at the end of the new one.
    #[gpui_kit::test]
    fn the_shared_beginning_into_both_fields(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("platzwart-rename-prefix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let entries = vec![dir.join("Urlaub 2024 - 001.jpg"), dir.join("Urlaub 2024 - 002.jpg"), dir.join("Urlaub 2024 - 013.jpg")];
        let (panel, cx) = cx.add_window_view(RenamePanel::new);
        panel.update_in(cx, |panel, window, cx| panel.set_entries(entries.clone(), window, cx));
        cx.simulate_resize(size(px(900.), px(600.)));
        cx.run_until_parked();

        let button = cx.debug_bounds("rename-prefix").expect("button drawn");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();

        let (find, with) = panel.read_with(cx, |panel, _| (panel.find.clone(), panel.with.clone()));
        let expected = "Urlaub 2024 - 0";
        assert_eq!(find.read_with(cx, |input, _| input.value().to_string()), expected);
        assert_eq!(with.read_with(cx, |input, _| input.value().to_string()), expected);
        assert_eq!(with.read_with(cx, |input, _| input.cursor()), expected.len(), "caret at the end");
        let focused = cx.update(|window, cx| gpui_kit::Focusable::focus_handle(with.read(cx), cx).is_focused(window));
        assert!(focused, "the new text field has the focus");
        // Unchanged names so far: nothing would be renamed.
        panel.read_with(cx, |panel, _| assert!(panel.plan.as_ref().unwrap().iter().all(|item| item.old_text == item.new_text)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
