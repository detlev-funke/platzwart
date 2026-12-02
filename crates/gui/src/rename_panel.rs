//! "Rename": renames many entries at once (see `platzwart_core::rename`):
//! replace a text, apply a template or a regular expression – to the names,
//! or to the paths relative to the entries' common folder. The preview shows
//! every new name with its conflicts; "Rename" carries it out, moving
//! entries between folders where the path changes and removing folders left
//! empty. The app keeps what was done for undo.

use std::ops::Range;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use platzwart_core::rename::{self, Applied, Options, Planned, Rule, RuleError, Status};

dock_panel!(RenamePanel, "rename", "Rename");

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

pub struct RenamePanel {
    entries: Vec<PathBuf>,
    find: Entity<InputState>,
    with: Entity<InputState>,
    mode: Mode,
    case_sensitive: bool,
    with_path: bool,
    plan: Result<Vec<Planned>, RuleError>,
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
            plan: Ok(Vec::new()),
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        panel.set_placeholders(window, cx);
        panel
    }

    /// Rename these entries (the selection the panel was opened for).
    pub fn set_entries(&mut self, entries: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.entries = entries;
        self.replan(cx);
        let find = self.find.clone();
        window.focus(&find.focus_handle(cx), cx);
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

    fn replan(&mut self, cx: &mut Context<Self>) {
        let options = Options { rule: self.rule(cx), with_path: self.with_path };
        self.plan = rename::plan(&self.entries, &options);
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let Ok(plan) = &self.plan else { return };
        let applied = rename::apply(plan);
        // Go on with the new names, so the next rule builds on this one.
        for entry in &mut self.entries {
            if let Some((_, to)) = applied.moved.iter().find(|(from, _)| from == entry) {
                *entry = to.clone();
            }
        }
        cx.emit(RenameEvent::Applied(applied));
        self.replan(cx);
    }

    fn render_row(&self, ix: usize, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let Ok(plan) = &self.plan else { return div().into_any_element() };
        let Some(item) = plan.get(ix) else { return div().into_any_element() };
        let (color, note) = match item.status {
            Status::Unchanged => (theme.muted_foreground, ""),
            Status::Rename => (theme.foreground, ""),
            Status::Conflict => (theme.danger, tr!("exists already")),
            Status::Invalid => (theme.danger, tr!("not a valid name")),
        };
        h_flex()
            .id(("rename-row", ix))
            .h(crate::zoom::scaled(24., cx))
            .px_2()
            .gap_2()
            .text_sm()
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(theme.muted_foreground).child(item.old_text.clone()))
            .child(Icon::new(IconName::ArrowRight).xsmall().text_color(theme.muted_foreground))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(color).child(item.new_text.clone()))
            .child(div().w(px(120.)).text_xs().text_color(theme.danger).child(note))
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
                .child(tr!("Select files or folders and choose “Rename many …” in the context menu."))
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
        let (renamed, problems, error) = match &self.plan {
            Ok(plan) => (
                plan.iter().filter(|p| p.status == Status::Rename).count(),
                plan.iter().filter(|p| matches!(p.status, Status::Conflict | Status::Invalid)).count(),
                None,
            ),
            Err(err) => (0, 0, Some(err.to_string())),
        };
        let root = rename::common_root(&self.entries).display().to_string();
        let summary = match &error {
            Some(error) => error.clone(),
            None if problems > 0 => tr!(
                "{renamed} of {total} will be renamed · {problems} cannot be",
                renamed = renamed,
                total = self.entries.len(),
                problems = problems
            ),
            None => tr!("{renamed} of {total} will be renamed", renamed = renamed, total = self.entries.len()),
        };
        let rows = self.plan.as_ref().map_or(0, Vec::len);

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
                            .label(tr!("Include the path below {root}", root = root))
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
                    .child(div().flex_1().child(Input::new(&self.find)))
                    .child(Icon::new(IconName::ArrowRight).small().text_color(theme.muted_foreground))
                    .child(div().flex_1().child(Input::new(&self.with)))
                    .child(
                        Button::new("rename-apply")
                            .primary()
                            .label(tr!("Rename"))
                            .disabled(renamed == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    ),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(hint))
            .child(
                div()
                    .text_xs()
                    .text_color(if error.is_some() || problems > 0 { theme.danger } else { theme.muted_foreground })
                    .child(summary),
            )
            .child(
                div().flex_1().min_h(px(0.)).border_1().border_color(theme.border).rounded_md().child(
                    uniform_list("rename-preview", rows, cx.processor(|this, range: Range<usize>, _, cx| {
                        range.map(|ix| this.render_row(ix, cx)).collect::<Vec<_>>()
                    }))
                    .track_scroll(&self.scroll)
                    .size_full(),
                ),
            )
            .into_any_element()
    }
}
