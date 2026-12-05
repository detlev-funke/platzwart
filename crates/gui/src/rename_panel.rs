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
//!   changes, removing folders left empty).
//! - **Done**: what happened to each entry; "Next rule" goes on with the
//!   new names.
//!
//! Without a selection the panel takes the files the list shows (the
//! matches of a search, say) and follows them while in the preview.

use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::rename::{self, Applied, Options, Planned, Rule, RuleError, Status};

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
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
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
        let subscriptions = vec![cx.subscribe_in(&find, window, replan), cx.subscribe_in(&with, window, replan)];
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
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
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

    /// The rule or the entries changed: back to the preview, recomputed.
    fn replan(&mut self, cx: &mut Context<Self>) {
        let options = Options { rule: self.rule(cx), with_path: self.with_path };
        self.plan = rename::plan(&self.entries, &options);
        self.prefix = rename::common_prefix(&rename::texts(&self.entries, self.with_path), self.case_sensitive);
        self.stage = Stage::Preview;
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

    fn apply(&mut self, cx: &mut Context<Self>) {
        let Ok(plan) = &self.plan else { return };
        let applied = rename::apply(plan);
        cx.emit(RenameEvent::Applied(applied.clone()));
        self.stage = Stage::Done(applied);
        cx.notify();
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

    /// The rows the table shows in this step (indexes into the plan).
    fn rows(&self) -> Vec<usize> {
        let Ok(plan) = &self.plan else { return Vec::new() };
        match self.stage {
            Stage::Preview => (0..plan.len()).collect(),
            Stage::Apply | Stage::Done(_) => (0..plan.len()).filter(|&ix| plan[ix].status == Status::Rename).collect(),
        }
    }

    fn render_row(&self, row: usize, ix: usize, root: &Path, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let Ok(plan) = &self.plan else { return div().into_any_element() };
        let Some(item) = plan.get(ix) else { return div().into_any_element() };
        let (color, status) = match (&self.stage, &item.status) {
            (Stage::Done(applied), _) => match applied.errors.iter().find(|(from, _)| *from == item.from) {
                Some((_, err)) => (theme.danger, err.clone()),
                None => (theme.success, tr!("renamed").to_string()),
            },
            (_, Status::Unchanged) => (theme.muted_foreground, String::new()),
            (_, Status::Rename) => (theme.foreground, tr!("will be renamed").to_string()),
            (_, Status::Conflict) => (theme.danger, tr!("exists already").to_string()),
            (_, Status::Invalid) => (theme.danger, tr!("not a valid name").to_string()),
        };
        let folder = item.from.parent().and_then(|p| p.strip_prefix(root).ok()).map(|p| p.display().to_string()).unwrap_or_default();
        let cell = |text: String| div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(text);
        // As wide as the list: a row on its own only takes its content's
        // width, and its columns would not line up with the head.
        h_flex()
            .id(("rename-row", row))
            .w_full()
            .h(crate::zoom::scaled(26., cx))
            .px_2()
            .gap_3()
            .text_sm()
            .when(crate::lines::enabled(cx), |this| this.border_b_1().border_color(theme.table_row_border))
            .child(cell(item.old_text.clone()).text_color(theme.muted_foreground).debug_selector(|| format!("rename-cell-{row}-0")))
            .child(cell(item.new_text.clone()).text_color(color).debug_selector(|| format!("rename-cell-{row}-1")))
            .child(cell(folder).text_color(theme.muted_foreground).debug_selector(|| format!("rename-cell-{row}-2")))
            .child(
                div()
                    .w(px(140.))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(color)
                    .child(status)
                    .debug_selector(|| format!("rename-cell-{row}-3")),
            )
            .into_any_element()
    }

    fn render_header(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let title = |text: &'static str| div().flex_1().min_w(px(0.)).child(text);
        h_flex()
            .h(crate::zoom::scaled(28., cx))
            .px_2()
            .gap_3()
            .text_xs()
            .text_color(theme.table_head_foreground)
            .bg(theme.table_head)
            .border_b_1()
            .border_color(theme.border)
            .child(title(tr!("Current name")).debug_selector(|| "rename-head-0".into()))
            .child(title(tr!("New name")).debug_selector(|| "rename-head-1".into()))
            .child(title(tr!("Folder")).debug_selector(|| "rename-head-2".into()))
            .child(div().w(px(140.)).flex_shrink_0().child(tr!("Status")).debug_selector(|| "rename-head-3".into()))
            .into_any_element()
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
                let apply = Button::new("rename-to-apply")
                    .primary()
                    .label(tr!("Apply …"))
                    .disabled(renamed == 0)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.stage = Stage::Apply;
                        cx.notify();
                    }));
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
                let back = Button::new("rename-back").label(tr!("Back")).on_click(cx.listener(|this, _, _, cx| {
                    this.stage = Stage::Preview;
                    cx.notify();
                }));
                let now = Button::new("rename-now").primary().label(tr!("Rename now")).on_click(cx.listener(|this, _, _, cx| this.apply(cx)));
                (summary, theme.foreground, vec![back.into_any_element(), now.into_any_element()])
            }
            Stage::Done(applied) => {
                let summary = if applied.errors.is_empty() {
                    trn!(applied.moved.len(), "{n} entry renamed", "{n} entries renamed")
                } else {
                    tr!(
                        "{done} renamed, {failed} failed",
                        done = applied.moved.len(),
                        failed = applied.errors.len()
                    )
                };
                let color = if applied.errors.is_empty() { theme.success } else { theme.danger };
                let next = Button::new("rename-next").primary().label(tr!("Next rule")).on_click(cx.listener(|this, _, _, cx| this.next_rule(cx)));
                (summary, color, vec![next.into_any_element()])
            }
        };

        let rows = self.rows();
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
                v_flex()
                    .flex_1()
                    .min_h(px(0.))
                    .border_1()
                    .border_color(theme.border)
                    .rounded_md()
                    .overflow_hidden()
                    .child(self.render_header(cx))
                    .child(
                        uniform_list(
                            "rename-preview",
                            rows.len(),
                            cx.processor(move |this, range: Range<usize>, _, cx| {
                                let rows = this.rows();
                                let root = rename::common_root(&this.entries);
                                range.filter_map(|row| rows.get(row).map(|&ix| this.render_row(row, ix, &root, cx))).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .flex_1(),
                    ),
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
    use gpui_kit::{Modifiers, TestAppContext, px, size};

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
