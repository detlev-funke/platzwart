//! The value filter of a column, the same in every view with columns: a
//! popup with the column's values as a table – the value and how many
//! entries have it –, a search field above it that narrows the values, and
//! a checkbox in each row, so several values can be chosen at once. A
//! click on a column's title sorts the table by it, another the other way
//! round. What is chosen applies at once – the view filters live –; with
//! nothing chosen everything is shown.
//!
//! A view opens it with a right-click on a column's title
//! ([`Popup::open`]), draws it ([`Popup::render`]) and counts the values
//! itself ([`Popup::count`]): a long list on a thread, while the table says
//! "Loading …".

use std::collections::{HashMap, HashSet};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, Size, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::format;

/// From this many rows on, a view counts the values on a thread: below,
/// it takes no time worth one, and the table would say "Loading …" for a
/// moment.
pub const THREAD_FROM: usize = 2_000;

/// The values chosen; `None`: none – everything is shown.
pub type Chosen = Option<HashSet<String>>;

#[derive(Clone, Debug, PartialEq)]
pub enum ValueFilterEvent {
    /// Other values chosen (`None`: none any more, all shown).
    Changed(Chosen),
    /// To be closed: Escape, Enter or a click outside.
    Closed,
}

/// Counts values: how many of each, the most frequent first (then by value).
pub fn count(values: impl IntoIterator<Item = String>) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for value in values {
        *counts.entry(value).or_default() += 1;
    }
    let mut counts: Vec<(String, usize)> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
}

/// What a name column offers to choose from: the name's first letter.
pub fn first_letter(name: &str) -> String {
    name.chars().next().map_or_else(|| "–".to_string(), |c| c.to_uppercase().to_string())
}

/// What a size column offers to choose from: sizes in ranges.
pub fn size_bucket(size: u64) -> String {
    let [_, kb, mb, gb, ..] = format::style_for(crate::i18n::language()).units;
    match size {
        0 => tr!("empty").to_string(),
        s if s < 1 << 10 => format!("< 1 {kb}"),
        s if s < 1 << 20 => format!("1 {kb} – 1 {mb}"),
        s if s < 100 << 20 => format!("1 – 100 {mb}"),
        s if s < 1 << 30 => format!("100 {mb} – 1 {gb}"),
        _ => format!("≥ 1 {gb}"),
    }
}

/// What a column of file counts offers to choose from: counts in ranges.
pub fn count_bucket(count: u64) -> String {
    match count {
        0 => tr!("no files").to_string(),
        1..=9 => "1 – 9".to_string(),
        10..=99 => "10 – 99".to_string(),
        100..=999 => "100 – 999".to_string(),
        _ => format!("≥ {}", format::count(1000)),
    }
}

/// An empty cell's value: "–", so it can be told and chosen.
pub fn or_dash(text: impl Into<String>) -> String {
    let text = text.into();
    if text.is_empty() { "–".to_string() } else { text }
}

/// A column of the popup's table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    Value,
    Count,
}

impl By {
    fn of(col_ix: usize) -> By {
        if col_ix == 0 { By::Value } else { By::Count }
    }
}

/// The popup's table: the values with their counts.
struct Values {
    /// The values with their counts; `None` while they are counted.
    counts: Option<Vec<(String, usize)>>,
    /// The values in lower case, to search and sort by.
    lower: Vec<String>,
    /// Indexes into `counts`: those the search leaves, in the order shown.
    shown: Vec<usize>,
    query: String,
    chosen: HashSet<String>,
    /// Sorted by this column, and whether the other way round.
    sort: (By, bool),
    /// What the column borders were dragged to (empty: as they start).
    widths: Vec<Pixels>,
    filter: WeakEntity<ValueFilter>,
}

impl Values {
    fn set_counts(&mut self, mut counts: Vec<(String, usize)>) {
        // Chosen values none has any more stay, so they can be taken back.
        let counted: HashSet<&str> = counts.iter().map(|(value, _)| value.as_str()).collect();
        let mut gone: Vec<String> = self.chosen.iter().filter(|v| !counted.contains(v.as_str())).cloned().collect();
        gone.sort();
        counts.extend(gone.into_iter().map(|value| (value, 0)));
        self.lower = counts.iter().map(|(value, _)| value.to_lowercase()).collect();
        self.counts = Some(counts);
        self.arrange();
    }

    fn set_query(&mut self, query: &str) {
        self.query = query.trim().to_lowercase();
        self.arrange();
    }

    /// Which values are shown, in which order.
    fn arrange(&mut self) {
        let Some(counts) = &self.counts else {
            self.shown.clear();
            return;
        };
        let lower = &self.lower;
        let mut shown: Vec<usize> = (0..counts.len()).filter(|&ix| lower[ix].contains(&self.query)).collect();
        let (by, descending) = self.sort;
        match by {
            By::Value => {
                shown.sort_by(|&a, &b| lower[a].cmp(&lower[b]).then_with(|| counts[a].0.cmp(&counts[b].0)));
                if descending {
                    shown.reverse();
                }
            }
            // Equal counts by value, either way.
            By::Count => shown.sort_by(|&a, &b| {
                let by_count = counts[a].1.cmp(&counts[b].1);
                if descending { by_count.reverse() } else { by_count }.then_with(|| lower[a].cmp(&lower[b]))
            }),
        }
        self.shown = shown;
    }

    /// A click on a column's title: sorted by it – values from A, counts
    /// largest first –, again: the other way round.
    fn sort_by(&mut self, by: By) {
        self.sort = match self.sort {
            (sorted, descending) if sorted == by => (by, !descending),
            _ => (by, by == By::Count),
        };
        self.arrange();
    }

    fn row(&self, row_ix: usize) -> Option<&(String, usize)> {
        let ix = *self.shown.get(row_ix)?;
        self.counts.as_ref()?.get(ix)
    }

    fn chosen(&self) -> Chosen {
        (!self.chosen.is_empty()).then(|| self.chosen.clone())
    }

    /// A row clicked: its value chosen, or not any more.
    fn toggle(&mut self, row_ix: usize) -> Option<Chosen> {
        let value = self.row(row_ix)?.0.clone();
        if !self.chosen.remove(&value) {
            self.chosen.insert(value);
        }
        Some(self.chosen())
    }

    /// How many of the values shown are chosen: (chosen, shown).
    fn shown_chosen(&self) -> (usize, usize) {
        let chosen = (0..self.shown.len()).filter(|&row| self.row(row).is_some_and(|(v, _)| self.chosen.contains(v))).count();
        (chosen, self.shown.len())
    }

    /// The head's checkbox: all values shown chosen – or, all of them
    /// chosen already, none of them.
    fn toggle_shown(&mut self) -> Chosen {
        let (chosen, shown) = self.shown_chosen();
        let all = chosen == shown;
        let values: Vec<String> = (0..shown).filter_map(|row| self.row(row).map(|(v, _)| v.clone())).collect();
        for value in values {
            if all {
                self.chosen.remove(&value);
            } else {
                self.chosen.insert(value);
            }
        }
        self.chosen()
    }

    /// Exactly the values shown (Enter after a search).
    fn choose_shown(&mut self) -> Chosen {
        self.chosen = (0..self.shown.len()).filter_map(|row| self.row(row).map(|(v, _)| v.clone())).collect();
        self.chosen()
    }

    fn text(&self, row_ix: usize, col_ix: usize) -> String {
        match self.row(row_ix) {
            Some((value, _)) if col_ix == 0 => value.clone(),
            Some((_, count)) => format::count(*count as u64),
            None => String::new(),
        }
    }
}

/// Tells the popup's owner what is chosen now.
fn tell(filter: &WeakEntity<ValueFilter>, chosen: Chosen, cx: &mut App) {
    filter.update(cx, |_, cx| cx.emit(ValueFilterEvent::Changed(chosen))).ok();
}

impl TableDelegate for Values {
    fn columns_count(&self, _: &App) -> usize {
        2
    }

    fn rows_count(&self, _: &App) -> usize {
        self.shown.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let (key, title, width) = if col_ix == 0 { ("value", tr!("Name"), 212.) } else { ("count", tr!("Count"), 76.) };
        let width = self.widths.get(col_ix).copied().unwrap_or(px(width));
        let mut column = Column::new(key, title).width(width);
        if col_ix == 1 {
            column = column.text_right();
        }
        // Only the sorted column shows an arrow.
        match self.sort {
            (by, false) if by == By::of(col_ix) => column.ascending(),
            (by, true) if by == By::of(col_ix) => column.descending(),
            _ => column,
        }
    }

    /// The title sorts on click; the value column's head has a checkbox
    /// for all values shown.
    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let by = By::of(col_ix);
        let title = div()
            .id(("value-filter-head", col_ix))
            .debug_selector(move || format!("value-filter-head-{col_ix}"))
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .cursor_pointer()
            .when(by == By::Count, |this| this.justify_end())
            .child(if by == By::Value { tr!("Name") } else { tr!("Count") })
            .on_click(cx.listener(move |table, _: &ClickEvent, _, cx| {
                table.delegate_mut().sort_by(by);
                table.refresh(cx);
                cx.notify();
            }));
        if by == By::Count {
            return h_flex().size_full().child(title);
        }
        let (chosen, shown) = self.shown_chosen();
        let table = cx.entity().downgrade();
        h_flex()
            .size_full()
            .gap_2()
            .child(
                div().debug_selector(|| "value-filter-all".into()).child(
                    Checkbox::new("value-filter-all")
                        .small()
                        .checked(shown > 0 && chosen == shown)
                        .indeterminate(chosen > 0 && chosen < shown)
                        .on_click(move |_, _, cx| {
                            table
                                .update(cx, |t, cx| {
                                    let chosen = t.delegate_mut().toggle_shown();
                                    cx.notify();
                                    tell(&t.delegate().filter, chosen, cx);
                                })
                                .ok();
                        }),
                ),
            )
            .child(title)
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        self.sort = match sort {
            ColumnSort::Default => (By::Count, true),
            ColumnSort::Ascending => (By::of(col_ix), false),
            ColumnSort::Descending => (By::of(col_ix), true),
        };
        self.arrange();
        cx.notify();
    }

    /// A click anywhere in a row checks its value, or unchecks it.
    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        div()
            .id(("value-filter-row", row_ix))
            .debug_selector(move || format!("value-filter-row-{row_ix}"))
            .cursor_pointer()
            .when(!crate::lines::enabled(cx), |row| row.border_color(transparent_black()))
            .on_click(cx.listener(move |table, _: &ClickEvent, _, cx| {
                if let Some(chosen) = table.delegate_mut().toggle(row_ix) {
                    cx.notify();
                    tell(&table.delegate().filter, chosen, cx);
                }
            }))
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let text = self.text(row_ix, col_ix);
        let muted = cx.theme().muted_foreground;
        let cell = div()
            .debug_selector(move || format!("value-filter-cell-{row_ix}-{col_ix}"))
            .min_w(px(0.))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap();
        if col_ix == 1 {
            return cell.w_full().text_right().text_color(muted).child(text).into_any_element();
        }
        let checked = self.row(row_ix).is_some_and(|(value, _)| self.chosen.contains(value));
        h_flex()
            .w_full()
            .gap_2()
            // Only shows: the row takes the click.
            .child(Checkbox::new(("value-filter-check", row_ix)).small().checked(checked).tab_stop(false))
            .child(cell.flex_1().child(text))
            .into_any_element()
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.text(row_ix, col_ix).into())
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let text = if self.counts.is_none() { tr!("Loading …") } else { tr!("No values match") };
        h_flex()
            .debug_selector(|| "value-filter-empty".into())
            .size_full()
            .justify_center()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text)
    }
}

/// The popup: the column's title, the search field, the table of values
/// and below it what is chosen and "Show all".
pub struct ValueFilter {
    column: SharedString,
    /// Holds the search field and the table: whether the keys are here.
    focus: FocusHandle,
    search: Entity<InputState>,
    table: Entity<TableState<Values>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ValueFilterEvent> for ValueFilter {}

impl ValueFilter {
    /// The filter of column `column`, with what is chosen now; the values
    /// come with [`Self::set_counts`] (till then "Loading …"). The search
    /// field has the keys.
    pub fn new(column: impl Into<SharedString>, chosen: Chosen, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Search values")));
        let values = Values {
            counts: None,
            lower: Vec::new(),
            shown: Vec::new(),
            query: String::new(),
            chosen: chosen.unwrap_or_default(),
            sort: (By::Count, true),
            widths: Vec::new(),
            filter: cx.entity().downgrade(),
        };
        let table = cx.new(|cx| TableState::new(values, window, cx).row_selectable(false).col_selectable(false).col_movable(false));
        let subscriptions = vec![
            cx.subscribe(&search, |this, input, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value();
                    this.table.update(cx, |t, cx| {
                        t.delegate_mut().set_query(&query);
                        cx.notify();
                    });
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.enter(cx),
                _ => {}
            }),
            // Widths dragged stay when the table reads its columns anew.
            cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
                if let TableEvent::ColumnWidthsChanged(widths) = event {
                    table.update(cx, |t, _| t.delegate_mut().widths = widths.clone());
                }
            }),
        ];
        search.update(cx, |input, cx| input.focus(window, cx));
        Self { column: column.into(), focus: cx.focus_handle(), search, table, _subscriptions: subscriptions }
    }

    /// The values counted, with how many entries have each.
    pub fn set_counts(&mut self, counts: Vec<(String, usize)>, cx: &mut Context<Self>) {
        self.table.update(cx, |t, cx| {
            t.delegate_mut().set_counts(counts);
            cx.notify();
        });
        cx.notify();
    }

    /// Whether the values are still being counted.
    #[cfg(test)]
    pub fn is_counting(&self, cx: &App) -> bool {
        self.table.read(cx).delegate().counts.is_none()
    }

    /// Enter: with something searched, exactly the values found are
    /// chosen; closed either way.
    fn enter(&mut self, cx: &mut Context<Self>) {
        let chosen = self.table.update(cx, |t, cx| {
            let values = t.delegate_mut();
            if values.query.is_empty() || values.shown.is_empty() {
                return None;
            }
            cx.notify();
            Some(values.choose_shown())
        });
        if let Some(chosen) = chosen {
            cx.emit(ValueFilterEvent::Changed(chosen));
        }
        cx.emit(ValueFilterEvent::Closed);
    }

    /// "Show all": nothing chosen any more.
    fn show_all(&mut self, cx: &mut Context<Self>) {
        self.table.update(cx, |t, cx| {
            t.delegate_mut().chosen.clear();
            cx.notify();
        });
        cx.emit(ValueFilterEvent::Changed(None));
        cx.notify();
    }

    /// The values shown, in their order, with their counts (tests).
    #[cfg(test)]
    pub fn shown(&self, cx: &App) -> Vec<(String, usize)> {
        let values = self.table.read(cx).delegate();
        (0..values.shown.len()).filter_map(|row| values.row(row).cloned()).collect()
    }

    /// The values chosen, sorted (tests).
    #[cfg(test)]
    pub fn chosen(&self, cx: &App) -> Vec<String> {
        let mut chosen: Vec<String> = self.table.read(cx).delegate().chosen.iter().cloned().collect();
        chosen.sort();
        chosen
    }

    /// The search field (tests).
    #[cfg(test)]
    pub fn search(&self) -> &Entity<InputState> {
        &self.search
    }
}

impl Render for ValueFilter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let values = self.table.read(cx).delegate();
        let status = match values.chosen.len() {
            0 => tr!("Nothing chosen – all are shown").to_string(),
            n => tr!("{n} of {total} chosen", n = n, total = values.counts.as_ref().map_or(n, Vec::len)),
        };
        let row = crate::zoom::scaled(24., cx);
        v_flex()
            .id("value-filter")
            .debug_selector(|| "value-filter".into())
            .track_focus(&self.focus)
            .occlude()
            .w(crate::zoom::scaled(320., cx))
            .p_2()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .shadow_lg()
            .text_sm()
            // Before the search field, which would take Escape for itself.
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(ValueFilterEvent::Closed);
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(ValueFilterEvent::Closed)))
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr!("Filter by \"{column}\"", column = self.column)))
            .child(Input::new(&self.search).small().cleanable(true))
            .child(
                div()
                    .id("value-filter-table")
                    .h(crate::zoom::scaled(220., cx))
                    .border_1()
                    .border_color(theme.border)
                    .rounded_md()
                    .overflow_hidden()
                    .child(DataTable::new(&self.table).with_size(Size::Size(row))),
            )
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().debug_selector(|| "value-filter-status".into()).text_xs().text_color(theme.muted_foreground).child(status))
                    .child(
                        div().debug_selector(|| "value-filter-show-all".into()).child(
                            Button::new("value-filter-show-all")
                                .xsmall()
                                .ghost()
                                .label(tr!("Show all"))
                                .on_click(cx.listener(|this, _, _, cx| this.show_all(cx))),
                        ),
                    ),
            )
    }
}

/// An open value filter, as a view keeps it: which column it filters,
/// where it opened, and the thread counting the values.
pub struct Popup<K> {
    pub key: K,
    filter: Entity<ValueFilter>,
    at: Point<Pixels>,
    counting: Option<Task<()>>,
    _subscription: Subscription,
}

impl<K: Copy + 'static> Popup<K> {
    /// Opens the filter of column `key`, titled `title`, at `at`, with
    /// what is chosen now. `apply` takes what is chosen whenever it
    /// changes; `slot` is where the view keeps the popup – emptied when it
    /// closes. Closed by a key, the keys go back to the view.
    #[allow(clippy::too_many_arguments)]
    pub fn open<V: Focusable + 'static>(
        key: K,
        title: impl Into<SharedString>,
        chosen: Chosen,
        at: Point<Pixels>,
        slot: fn(&mut V) -> &mut Option<Popup<K>>,
        apply: impl Fn(&mut V, K, Chosen, &mut Context<V>) + 'static,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let filter = cx.new(|cx| ValueFilter::new(title, chosen, window, cx));
        let id = filter.entity_id();
        let subscription = cx.subscribe_in(&filter, window, move |view, filter, event: &ValueFilterEvent, window, cx| match event {
            ValueFilterEvent::Changed(chosen) => apply(view, key, chosen.clone(), cx),
            ValueFilterEvent::Closed => {
                // Not when a click outside took the keys elsewhere.
                let had_keys = filter.read(cx).focus.contains_focused(window, cx);
                let slot = slot(view);
                // Only this one: another may have opened since.
                if slot.as_ref().is_some_and(|popup| popup.filter.entity_id() == id) {
                    *slot = None;
                    if had_keys {
                        view.focus_handle(cx).focus(window, cx);
                    }
                    cx.notify();
                }
            }
        });
        Self { key, filter, at, counting: None, _subscription: subscription }
    }

    /// Counts the values with `work` – right away for a short list, else
    /// on a thread – and fills the table with what `then` makes of the
    /// result on the window's thread.
    pub fn count<V: 'static, R: Send + 'static>(
        &mut self,
        on_thread: bool,
        work: impl FnOnce() -> R + Send + 'static,
        then: impl FnOnce(R) -> Vec<(String, usize)> + 'static,
        cx: &mut Context<V>,
    ) {
        if !on_thread {
            let counts = then(work());
            self.filter.update(cx, |filter, cx| filter.set_counts(counts, cx));
            return;
        }
        let filter = self.filter.downgrade();
        let work = cx.background_executor().spawn(async move { work() });
        // Dropped with the popup: a filter closed meanwhile is not filled.
        self.counting = Some(cx.spawn(async move |_, cx| {
            let found = work.await;
            filter.update(cx, |filter, cx| filter.set_counts(then(found), cx)).ok();
        }));
    }

    /// The popup at the place it opened, over everything – to be drawn by
    /// the view every time it is drawn.
    pub fn render(&self) -> Deferred {
        deferred(anchored().position(self.at).snap_to_window_with_margin(px(8.)).child(self.filter.clone()))
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
    }

    /// The filter shown (tests).
    #[cfg(test)]
    pub fn filter(&self) -> &Entity<ValueFilter> {
        &self.filter
    }
}

#[cfg(test)]
mod pure_tests {
    use super::{count, first_letter, or_dash};

    #[test]
    fn values_counted_most_frequent_first() {
        let counts = count(["b", "a", "b", "c", "a", "b"].map(String::from));
        assert_eq!(counts, [("b".to_string(), 3), ("a".to_string(), 2), ("c".to_string(), 1)]);
        assert_eq!(first_letter("äpfel.txt"), "Ä");
        assert_eq!(first_letter(""), "–");
        assert_eq!(or_dash(""), "–");
        assert_eq!(or_dash("x"), "x");
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use std::collections::HashSet;

    use gpui_kit::test::TestQueryExt as _;
    use gpui_kit::{
        AppContext as _, Context, Entity, Focusable as _, IntoElement, Modifiers, ParentElement as _, Render, Styled as _, Subscription, TestAppContext,
        VisualTestContext, Window, div, point, px, size,
    };

    use super::{Chosen, ValueFilter, ValueFilterEvent, count};

    /// The filter drawn alone, with what it tells.
    struct Host {
        filter: Entity<ValueFilter>,
        _events: Subscription,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().p_2().child(self.filter.clone())
        }
    }

    type Events = Rc<RefCell<Vec<ValueFilterEvent>>>;

    fn open(cx: &mut TestAppContext, chosen: Chosen) -> (Entity<ValueFilter>, Events, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let events: Events = Rc::default();
        let told = events.clone();
        let (host, cx) = cx.add_window_view(move |window, cx| {
            let filter = cx.new(|cx| ValueFilter::new("Type", chosen, window, cx));
            let told = told.clone();
            let events = cx.subscribe(&filter, move |_, _, event: &ValueFilterEvent, _| told.borrow_mut().push(event.clone()));
            Host { filter, _events: events }
        });
        cx.simulate_resize(size(px(500.), px(500.)));
        cx.run_until_parked();
        let filter = host.read_with(cx, |h, _| h.filter.clone());
        (filter, events, cx)
    }

    fn fill(filter: &Entity<ValueFilter>, cx: &mut VisualTestContext) {
        let counts = count(["pdf", "jpg", "pdf", "txt", "jpg", "pdf", "Bild"].map(String::from));
        filter.update(cx, |f, cx| f.set_counts(counts, cx));
        cx.run_until_parked();
    }

    fn values(filter: &Entity<ValueFilter>, cx: &mut VisualTestContext) -> Vec<String> {
        filter.read_with(cx, |f, cx| f.shown(cx).into_iter().map(|(v, _)| v).collect())
    }

    fn click(cx: &mut VisualTestContext, selector: String) {
        let bounds = cx.debug_bounds(selector.clone().leak()).unwrap_or_else(|| panic!("{selector} drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
        cx.debug_bounds(selector.to_string().leak()).is_some()
    }

    /// Opened before the values are counted: "Loading …"; then a table of
    /// them – the value and how many have it, the most frequent first.
    #[gpui_kit::test]
    fn a_table_of_the_values_with_their_counts(cx: &mut TestAppContext) {
        let (filter, _, cx) = open(cx, None);
        assert!(filter.read_with(cx, |f, cx| f.is_counting(cx)));
        assert!(drawn(cx, "value-filter-empty"), "\"Loading …\" meanwhile");
        assert!(!drawn(cx, "value-filter-row-0"));

        fill(&filter, cx);
        assert!(!filter.read_with(cx, |f, cx| f.is_counting(cx)));
        assert_eq!(values(&filter, cx), ["pdf", "jpg", "Bild", "txt"]);
        assert!(!drawn(cx, "value-filter-empty"));
        for (row, (value, count)) in [("pdf", "3"), ("jpg", "2"), ("Bild", "1")].into_iter().enumerate() {
            let (name, number) = (cx.debug_bounds(format!("value-filter-cell-{row}-0").leak()), cx.debug_bounds(format!("value-filter-cell-{row}-1").leak()));
            let (name, number) = (name.expect("the value drawn"), number.expect("the count drawn"));
            assert!(number.left() > name.left(), "{value}: the count in its own column, right of the value");
            let label = cx.update(|window, _| window.try_find_by_label(&format!("{value}, {count}")).is_some());
            assert!(label, "row {row} reads \"{value}, {count}\"");
        }
    }

    /// Typing in the search field narrows the values (without case); with
    /// nothing found the table says so. Emptied, all are there again.
    #[gpui_kit::test]
    fn the_search_narrows_the_values(cx: &mut TestAppContext) {
        let (filter, _, cx) = open(cx, None);
        fill(&filter, cx);
        let focused = filter.read_with(cx, |f, cx| f.search().read(cx).focus_handle(cx));
        assert!(cx.update(|window, _| focused.is_focused(window)), "the search field has the keys");
        cx.simulate_input("P");
        assert_eq!(values(&filter, cx), ["pdf", "jpg"]);
        cx.simulate_input("zz");
        assert_eq!(values(&filter, cx), Vec::<String>::new());
        assert!(drawn(cx, "value-filter-empty"), "\"No values match\"");
        cx.simulate_keystrokes("backspace backspace backspace");
        assert_eq!(values(&filter, cx), ["pdf", "jpg", "Bild", "txt"]);
    }

    /// A click on a row checks its value – several at once –, another
    /// unchecks it; each change is told at once. None left: all shown.
    #[gpui_kit::test]
    fn rows_check_several_values(cx: &mut TestAppContext) {
        let (filter, events, cx) = open(cx, None);
        fill(&filter, cx);
        click(cx, "value-filter-row-0".into());
        click(cx, "value-filter-cell-2-0".into());
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), ["Bild", "pdf"]);
        let set = |values: &[&str]| Some(values.iter().map(|v| v.to_string()).collect::<HashSet<_>>());
        assert_eq!(*events.borrow(), [ValueFilterEvent::Changed(set(&["pdf"])), ValueFilterEvent::Changed(set(&["pdf", "Bild"]))]);
        // The checkbox itself too.
        let check = cx.debug_bounds("value-filter-cell-0-0").expect("the first value");
        cx.simulate_click(point(check.left() - px(12.), check.center().y), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), ["Bild"]);
        click(cx, "value-filter-row-2".into());
        assert_eq!(events.borrow().last(), Some(&ValueFilterEvent::Changed(None)), "none left");
        assert_eq!(events.borrow().len(), 4);
    }

    /// A click on a title sorts the table by it – values from A, counts
    /// largest first –, another the other way round.
    #[gpui_kit::test]
    fn the_table_sorts_by_its_columns(cx: &mut TestAppContext) {
        let (filter, _, cx) = open(cx, None);
        fill(&filter, cx);
        click(cx, "value-filter-head-0".into());
        assert_eq!(values(&filter, cx), ["Bild", "jpg", "pdf", "txt"]);
        click(cx, "value-filter-head-0".into());
        assert_eq!(values(&filter, cx), ["txt", "pdf", "jpg", "Bild"]);
        click(cx, "value-filter-head-1".into());
        assert_eq!(values(&filter, cx), ["pdf", "jpg", "Bild", "txt"]);
        click(cx, "value-filter-head-1".into());
        assert_eq!(values(&filter, cx), ["Bild", "txt", "jpg", "pdf"], "fewest first, equal ones by value");
        // Sorting chooses nothing.
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), Vec::<String>::new());
    }

    /// The checkbox in the head chooses all values shown – those the
    /// search leaves –, then none of them; "Show all" lifts the filter.
    #[gpui_kit::test]
    fn the_head_chooses_all_shown_and_show_all_none(cx: &mut TestAppContext) {
        let (filter, events, cx) = open(cx, None);
        fill(&filter, cx);
        cx.simulate_input("p");
        click(cx, "value-filter-all".into());
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), ["jpg", "pdf"]);
        click(cx, "value-filter-all".into());
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), Vec::<String>::new());
        click(cx, "value-filter-all".into());
        click(cx, "value-filter-show-all".into());
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), Vec::<String>::new());
        assert_eq!(events.borrow().last(), Some(&ValueFilterEvent::Changed(None)));
    }

    /// Opened with values chosen: they are checked – also one none has any
    /// more, which stays to be unchecked.
    #[gpui_kit::test]
    fn what_was_chosen_stays_checked(cx: &mut TestAppContext) {
        let (filter, _, cx) = open(cx, Some(["jpg".to_string(), "gif".to_string()].into()));
        fill(&filter, cx);
        assert_eq!(filter.read_with(cx, |f, cx| f.shown(cx)).last(), Some(&("gif".to_string(), 0)));
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), ["gif", "jpg"]);
        click(cx, "value-filter-row-4".into());
        assert_eq!(filter.read_with(cx, |f, cx| f.chosen(cx)), ["jpg"]);
    }

    /// Enter after a search chooses exactly the values found and closes;
    /// Enter with nothing searched only closes, as does Escape.
    #[gpui_kit::test]
    fn enter_takes_what_is_found_escape_closes(cx: &mut TestAppContext) {
        let (filter, events, cx) = open(cx, Some(["txt".to_string()].into()));
        fill(&filter, cx);
        cx.simulate_input("g");
        cx.simulate_keystrokes("enter");
        let found = Some(["jpg".to_string()].into_iter().collect::<HashSet<_>>());
        assert_eq!(*events.borrow(), [ValueFilterEvent::Changed(found), ValueFilterEvent::Closed]);
        events.borrow_mut().clear();
        cx.simulate_keystrokes("backspace");
        cx.simulate_keystrokes("enter");
        assert_eq!(*events.borrow(), [ValueFilterEvent::Closed]);
        events.borrow_mut().clear();
        cx.simulate_keystrokes("escape");
        assert_eq!(*events.borrow(), [ValueFilterEvent::Closed]);
        // A click outside closes too; one inside does not.
        events.borrow_mut().clear();
        click(cx, "value-filter-status".into());
        assert!(events.borrow().is_empty(), "a click inside: {:?}", events.borrow());
        cx.simulate_click(point(px(490.), px(490.)), Modifiers::none());
        assert_eq!(*events.borrow(), [ValueFilterEvent::Closed]);
    }
}
