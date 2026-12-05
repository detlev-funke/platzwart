//! Typing help for the chip fields (search, exclusions, a group's members)
//! (groups are typed by their short code: `@code`, `@doc`, `@img`, …).
//!
//! While a word is typed, a list below the field shows what it may become,
//! each with what it means: `@co` the search groups (and what they hold),
//! `*.p` extensions (and their group), a plain word groups of that name –
//! in the exclusions also folders and files commonly left out. ↓ with
//! nothing typed lists everything there is to choose, to look through.
//! ↑/↓ choose, Enter takes the chosen one (for `@…` the first is chosen at
//! once), Tab the chosen or first one, Escape closes the list.


use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Enter, Escape, IndentInline, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::search::TYPE_GROUPS;

use crate::search_chips::{self, ChipKind, ChipText as _};

/// How many entries a typed word gets at most (all groups for `@`).
const MAX_ITEMS: usize = 10;

/// Which field the help is for: how words are separated and what fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// The search field: words end at spaces and commas; a pick is a chip.
    Search,
    /// The exclusions: entries end at commas and semicolons (names may
    /// hold spaces); folders and files commonly left out are offered too.
    Exclusions,
    /// A group's members in the group dialog: a pick is written as text.
    Members,
}

/// What an entry looks like (icon and color, as its chip).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Group,
    Own,
    Extension,
    Folder,
    File,
    List,
}

impl Look {
    pub fn icon(self) -> IconName {
        match self {
            Look::Group => IconName::FileType,
            Look::Own => IconName::Star,
            Look::Extension => IconName::FileText,
            Look::Folder => IconName::Folder,
            Look::File => IconName::File,
            Look::List => IconName::ListChecks,
        }
    }

    /// The chip colors of the search field.
    pub fn color(self) -> Hsla {
        match self {
            Look::Group => hsla(0.78, 0.55, 0.55, 1.),
            Look::Own => hsla(0.38, 0.55, 0.42, 1.),
            Look::Extension => hsla(0.08, 0.85, 0.5, 1.),
            Look::Folder => hsla(0.58, 0.65, 0.5, 1.),
            Look::File => hsla(0.45, 0.5, 0.4, 1.),
            Look::List => hsla(0.0, 0.65, 0.5, 1.),
        }
    }

    pub fn of(kind: &ChipKind) -> Self {
        match kind {
            ChipKind::Extension(_) => Look::Extension,
            ChipKind::Folder(_) => Look::Folder,
            ChipKind::Group(_) => Look::Group,
            ChipKind::Own(_) => Look::Own,
            ChipKind::List(_) => Look::List,
        }
    }
}

/// One entry of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// As typed: `@code`, `*.pdf`, `node_modules/`.
    pub typed: String,
    /// The name shown: the group, the extension, the entry.
    pub label: String,
    /// What it holds or means.
    pub detail: String,
    pub look: Look,
    /// The heading of its part of the list.
    pub section: &'static str,
}

/// The word being typed at the end of `text`, and where it starts; `None`
/// once it is finished (the text ends with a separator) or there is none.
pub fn current_word(text: &str, field: Field) -> Option<(usize, &str)> {
    let separators: &[char] = match field {
        Field::Exclusions => &[',', ';'],
        Field::Search | Field::Members => &[' ', ','],
    };
    if text.ends_with(separators) {
        return None;
    }
    let start = text.rfind(separators).map_or(0, |i| i + 1);
    let word = &text[start..];
    let trimmed = word.trim_start();
    (!trimmed.trim_end().is_empty()).then(|| (start + word.len() - trimmed.len(), trimmed))
}

/// The built-in groups, then one's own.
pub fn all_groups() -> Vec<ChipKind> {
    TYPE_GROUPS
        .iter()
        .map(|(key, _)| ChipKind::Group(key))
        .chain(search_chips::own_groups().into_iter().map(|g| ChipKind::Own(g.name)))
        .collect()
}

fn group_entry(group: &ChipKind) -> Suggestion {
    let section = if matches!(group, ChipKind::Own(_)) { tr!("Your groups") } else { tr!("File types") };
    // Typed as its code, shown with its name and what it holds.
    Suggestion { typed: group.label(), label: group.name(), detail: group.holds(), look: Look::of(group), section }
}

/// The groups a word may mean: by code or name, from their start (`@`
/// alone: all of them).
fn groups_for(word: &str) -> Vec<Suggestion> {
    let word = word.to_lowercase();
    all_groups()
        .iter()
        .filter(|group| {
            let code = group.label().trim_start_matches('@').to_lowercase();
            code.starts_with(&word) || group.name().to_lowercase().starts_with(&word)
        })
        .map(group_entry)
        .collect()
}

/// The known extensions starting with `start`, shortest first, each with
/// its group.
fn extensions_for(start: &str) -> Vec<Suggestion> {
    let start = start.to_lowercase();
    let mut found: Vec<(&str, &str)> = Vec::new();
    for (key, extensions) in TYPE_GROUPS {
        for ext in extensions.iter().filter(|e| e.starts_with(&start)) {
            if !found.iter().any(|(e, _)| e == ext) {
                found.push((ext, key));
            }
        }
    }
    found.sort_by_key(|(ext, _)| (ext.len(), *ext));
    found
        .into_iter()
        .take(MAX_ITEMS)
        .map(|(ext, key)| Suggestion {
            typed: format!("*.{ext}"),
            label: format!("*.{ext}"),
            detail: search_chips::group_label(key).to_string(),
            look: Look::Extension,
            section: tr!("Extensions"),
        })
        .collect()
}

/// Folders and files often left out, with what they are.
fn common_exclusions() -> Vec<(&'static str, &'static str)> {
    vec![
        ("node_modules/", tr!("JavaScript packages")),
        (".git/", tr!("Git repository data")),
        ("target/", tr!("Build output")),
        ("build/", tr!("Build output")),
        ("dist/", tr!("Build output")),
        ("bin/", tr!("Build output")),
        ("obj/", tr!("Build output")),
        ("__pycache__/", tr!("Python cache")),
        (".venv/", tr!("Python environment")),
        (".idea/", tr!("Editor settings")),
        (".vscode/", tr!("Editor settings")),
        ("$RECYCLE.BIN/", tr!("Recycle bin")),
        ("Thumbs.db", tr!("Windows thumbnail cache")),
        ("desktop.ini", tr!("Windows folder settings")),
        (".DS_Store", tr!("macOS folder data")),
        ("*.tmp", tr!("Temporary files")),
        ("*.log", tr!("Log files")),
        ("*.bak", tr!("Backups")),
        ("~$*", tr!("Office lock files")),
    ]
}

fn exclusions_for(word: &str) -> Vec<Suggestion> {
    // `*.log` is found by `log`, `.git/` by `git` – and each by itself.
    let bare = |s: &str| s.trim_start_matches(['*', '.', '~', '$']).to_lowercase();
    let (whole, word) = (word.to_lowercase(), bare(word));
    common_exclusions()
        .into_iter()
        .filter(|(entry, _)| entry.to_lowercase().starts_with(&whole) || (!word.is_empty() && bare(entry).starts_with(&word)))
        .map(|(entry, detail)| {
            let look = if entry.ends_with('/') {
                Look::Folder
            } else if entry.starts_with("*.") {
                Look::Extension
            } else {
                Look::File
            };
            Suggestion { typed: entry.to_string(), label: entry.to_string(), detail: detail.to_string(), look, section: tr!("Often left out") }
        })
        .collect()
}

/// What the word may become, and whether the first entry is chosen at once
/// (for `@…`, which is nothing else). `None`: everything there is (↓ with
/// nothing typed).
/// The file lists there are (see `marks`) whose name starts with `start`.
fn lists_for(start: &str) -> Vec<Suggestion> {
    let start = start.to_lowercase();
    crate::marks::known_lists()
        .into_iter()
        .filter(|name| name.to_lowercase().starts_with(&start))
        .map(|name| {
            let list = ChipKind::List(name);
            Suggestion { typed: list.label(), label: list.name(), detail: list.holds(), look: Look::List, section: tr!("File lists") }
        })
        .take(MAX_ITEMS)
        .collect()
}

pub fn suggestions(word: Option<&str>, field: Field) -> (Vec<Suggestion>, bool) {
    let Some(word) = word else {
        let mut all = if field == Field::Exclusions { exclusions_for("") } else { Vec::new() };
        all.extend(groups_for(""));
        all.extend(lists_for(""));
        return (all, false);
    };
    if let Some(group) = word.strip_prefix('@') {
        return (groups_for(group), true);
    }
    if let Some(list) = word.strip_prefix('&') {
        return (lists_for(list), true);
    }
    if let Some(start) = word.strip_prefix("*.").or_else(|| word.strip_prefix('.')).filter(|s| !s.is_empty()) {
        let mut found = extensions_for(start);
        if field == Field::Exclusions {
            let entries = exclusions_for(word);
            found.retain(|s| !entries.iter().any(|e| e.typed == s.typed));
            found.splice(0..0, entries);
        }
        found.truncate(MAX_ITEMS);
        return (found, false);
    }
    if word.contains(['/', '\\', '*', '?']) {
        return (Vec::new(), false);
    }
    let mut found = if field == Field::Exclusions { exclusions_for(word) } else { Vec::new() };
    if word.chars().count() >= 2 {
        found.extend(groups_for(word));
        // An extension written without `*.`: offer it as one.
        let lower = word.to_lowercase();
        let known = TYPE_GROUPS.iter().find(|(_, extensions)| extensions.contains(&lower.as_str()));
        if let Some((key, _)) = known.filter(|_| field != Field::Exclusions || !found.iter().any(|s| s.typed == format!("*.{lower}"))) {
            found.push(Suggestion {
                typed: format!("*.{lower}"),
                label: format!("*.{lower}"),
                detail: search_chips::group_label(key).to_string(),
                look: Look::Extension,
                section: tr!("Extensions"),
            });
        }
    }
    found.truncate(MAX_ITEMS);
    (found, false)
}

pub enum ChipHelpEvent {
    /// An entry was taken; its word is gone from the field already (in
    /// [`Field::Members`] it was written there instead).
    Pick(Suggestion),
}

impl EventEmitter<ChipHelpEvent> for ChipHelp {}

/// The list below one input. Place it in the field (which needs
/// `.relative()`), and pass the field through [`keys`].
pub struct ChipHelp {
    input: Entity<InputState>,
    field: Field,
    items: Vec<Suggestion>,
    selected: Option<usize>,
    /// The word Escape closed the list for: it stays closed until the word
    /// changes.
    dismissed: Option<String>,
    width: f32,
    _subscription: Subscription,
}

impl ChipHelp {
    pub fn new(input: &Entity<InputState>, field: Field, width: f32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe_in(input, window, |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change | InputEvent::Focus if input.focus_handle(cx).is_focused(window) => this.refresh(cx),
            InputEvent::Blur => this.close(cx),
            _ => {}
        });
        Self { input: input.clone(), field, items: Vec::new(), selected: None, dismissed: None, width, _subscription: subscription }
    }

    #[cfg(test)]
    pub fn items(&self) -> &[Suggestion] {
        &self.items
    }

    #[cfg(test)]
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn is_open(&self) -> bool {
        !self.items.is_empty()
    }

    fn word(&self, cx: &App) -> Option<(usize, String)> {
        let text = self.input.read(cx).value();
        current_word(&text, self.field).map(|(at, word)| (at, word.to_string()))
    }

    /// The list for the word typed now.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let word = self.word(cx).map(|(_, w)| w);
        if word.is_some() && word == self.dismissed {
            self.items.clear();
        } else {
            self.dismissed = None;
            let (items, choose_first) = match &word {
                Some(word) => suggestions(Some(word), self.field),
                None => (Vec::new(), false),
            };
            self.items = items;
            self.selected = (choose_first && !self.items.is_empty()).then_some(0);
        }
        cx.notify();
    }

    /// ↓ on a closed list: what the word may become, or (nothing typed)
    /// everything there is.
    pub fn browse(&mut self, cx: &mut Context<Self>) {
        let word = self.word(cx).map(|(_, w)| w);
        self.dismissed = None;
        self.items = suggestions(word.as_deref(), self.field).0;
        self.selected = (!self.items.is_empty()).then_some(0);
        cx.notify();
    }

    pub fn select_next(&mut self, cx: &mut Context<Self>) {
        if !self.items.is_empty() {
            self.selected = Some(self.selected.map_or(0, |s| (s + 1) % self.items.len()));
            cx.notify();
        }
    }

    pub fn select_prev(&mut self, cx: &mut Context<Self>) {
        if !self.items.is_empty() {
            let last = self.items.len() - 1;
            self.selected = Some(self.selected.map_or(last, |s| if s == 0 { last } else { s - 1 }));
            cx.notify();
        }
    }

    /// Escape: closed until the word changes.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.dismissed = self.word(cx).map(|(_, w)| w);
        self.items.clear();
        self.selected = None;
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if !self.items.is_empty() || self.dismissed.is_some() {
            self.items.clear();
            self.selected = None;
            self.dismissed = None;
            cx.notify();
        }
    }

    /// Takes entry `ix`: its word leaves the field (or, for a group's
    /// members, is replaced by it).
    pub fn pick(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(ix).cloned() else { return };
        let text = self.input.read(cx).value().to_string();
        let start = self.word(cx).map_or(text.len(), |(at, _)| at);
        let mut rest = text[..start].to_string();
        if self.field == Field::Members {
            rest.push_str(&item.typed);
            rest.push(' ');
        }
        self.items.clear();
        self.selected = None;
        self.input.update(cx, |input, cx| input.set_value(rest, window, cx));
        cx.emit(ChipHelpEvent::Pick(item));
        cx.notify();
    }

    /// Enter: the chosen entry; Tab (`or_first`): the chosen or first one.
    /// Whether one was taken.
    pub fn pick_chosen(&mut self, or_first: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let ix = self.selected.or((or_first && !self.items.is_empty()).then_some(0));
        match ix {
            Some(ix) => {
                self.pick(ix, window, cx);
                true
            }
            None => false,
        }
    }

    fn render_item(&self, ix: usize, item: &Suggestion, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, accent) = (theme.muted_foreground, theme.accent);
        let color = item.look.color();
        h_flex()
            .id(("chip-help", ix))
            .debug_selector(move || format!("chip-help-{ix}"))
            .w_full()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .when(self.selected == Some(ix), |this| this.bg(accent))
            .hover(move |s| s.bg(accent.opacity(0.6)))
            // On press, so the field keeps the focus.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.pick(ix, window, cx);
                }),
            )
            .child(Icon::new(item.look.icon()).small().text_color(color))
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().text_sm().child(item.label.clone()))
                            .when(item.typed != item.label, |this| {
                                this.child(div().text_xs().font_family(if cfg!(target_os = "macos") { "Menlo" } else { "Consolas" }).text_color(muted).child(item.typed.clone()))
                            }),
                    )
                    .when(!item.detail.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(item.detail.clone()),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Render for ChipHelp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Out of the field's flow, at its lower left corner.
        let anchor = div().absolute().left_0().top_full();
        if self.items.is_empty() || !self.input.focus_handle(cx).is_focused(window) {
            return anchor;
        }
        let theme = cx.theme().clone();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut section = "";
        for (ix, item) in self.items.clone().iter().enumerate() {
            if item.section != section {
                section = item.section;
                rows.push(
                    div()
                        .px_2()
                        .pt_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(section)
                        .into_any_element(),
                );
            }
            rows.push(self.render_item(ix, item, cx));
        }
        anchor.child(
            deferred(
                v_flex()
                    .id("chip-help")
                    .absolute()
                    .top_0()
                    .left_0()
                    .mt_1()
                    .w(crate::zoom::scaled(self.width, cx))
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .p_1()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .shadow_lg()
                    .occlude()
                    .children(rows)
                    .child(
                        div()
                            .px_2()
                            .pt_1()
                            .mt_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(tr!("↑↓ choose · Enter or Tab takes it · Esc closes")),
                    ),
            )
            .with_priority(3),
        )
    }
}

/// The list's keys on the field around the input: they reach it before the
/// input, and only while there is something to do (↓ opens it).
pub fn keys<E: InteractiveElement>(element: E, help: &Entity<ChipHelp>) -> E {
    element
        .capture_action({
            let help = help.clone();
            move |_: &MoveDown, _, cx| {
                let open = help.update(cx, |help, cx| {
                    if help.is_open() {
                        help.select_next(cx);
                    } else {
                        help.browse(cx);
                    }
                    help.is_open()
                });
                if open {
                    cx.stop_propagation();
                }
            }
        })
        .capture_action({
            let help = help.clone();
            move |_: &MoveUp, _, cx| {
                if help.read(cx).is_open() {
                    help.update(cx, |help, cx| help.select_prev(cx));
                    cx.stop_propagation();
                }
            }
        })
        .capture_action({
            let help = help.clone();
            move |_: &Enter, window, cx| {
                if help.update(cx, |help, cx| help.pick_chosen(false, window, cx)) {
                    cx.stop_propagation();
                }
            }
        })
        .capture_action({
            let help = help.clone();
            move |_: &IndentInline, window, cx| {
                if help.update(cx, |help, cx| help.pick_chosen(true, window, cx)) {
                    cx.stop_propagation();
                }
            }
        })
        .capture_action({
            let help = help.clone();
            move |_: &Escape, _, cx| {
                if help.read(cx).is_open() {
                    help.update(cx, |help, cx| help.dismiss(cx));
                    cx.stop_propagation();
                }
            }
        })
}

#[cfg(test)]
mod tests {
    use super::{Field, Look, current_word, suggestions};
    use crate::search_chips;

    #[test]
    fn the_word_being_typed() {
        assert_eq!(current_word("rechnung @co", Field::Search), Some((9, "@co")));
        assert_eq!(current_word("rechnung ", Field::Search), None);
        assert_eq!(current_word("", Field::Search), None);
        // Exclusions may hold spaces; they end at commas.
        assert_eq!(current_word("Neuer Ord", Field::Exclusions), Some((0, "Neuer Ord")));
        assert_eq!(current_word("a, node", Field::Exclusions), Some((3, "node")));
        assert_eq!(current_word("a;", Field::Exclusions), None);
    }

    #[test]
    fn groups_for_an_at() {
        // `@` alone: all built-in groups, the first chosen at once.
        let (all, chosen) = suggestions(Some("@"), Field::Search);
        assert!(chosen && all.len() >= 8);
        assert_eq!(all[0].typed, "@code");
        assert!(all[0].detail.contains("*.rs"), "{:?}", all[0]);
        // By code or by the name shown.
        let (found, _) = suggestions(Some("@im"), Field::Search);
        assert_eq!(found.iter().map(|s| s.typed.as_str()).collect::<Vec<_>>(), ["@img"]);
        let label = search_chips::group_label("audio").to_lowercase();
        let (found, _) = suggestions(Some(&format!("@{}", &label[..3])), Field::Search);
        assert!(found.iter().any(|s| s.typed == "@audio"));
        assert!(suggestions(Some("@gibtsnicht"), Field::Search).0.is_empty());
    }

    #[test]
    fn extensions_with_their_group() {
        let (found, chosen) = suggestions(Some("*.p"), Field::Search);
        assert!(!chosen);
        let typed: Vec<&str> = found.iter().map(|s| s.typed.as_str()).collect();
        assert!(typed.contains(&"*.pdf") && typed.contains(&"*.png"), "{typed:?}");
        assert!(found.len() <= super::MAX_ITEMS);
        let (found, _) = suggestions(Some(".pdf"), Field::Search);
        assert_eq!(found[0].typed, "*.pdf");
        assert_eq!(found[0].detail, search_chips::group_label("doc"));
        // A known extension without `*.`, offered as one.
        let (found, _) = suggestions(Some("mp3"), Field::Search);
        assert!(found.iter().any(|s| s.typed == "*.mp3" && s.look == Look::Extension));
        // Plain words of one letter or with path characters get nothing.
        assert!(suggestions(Some("a"), Field::Search).0.is_empty());
        assert!(suggestions(Some("src/"), Field::Search).0.is_empty());
    }

    #[test]
    fn exclusions_offer_what_is_often_left_out() {
        let (found, _) = suggestions(Some("node"), Field::Exclusions);
        assert_eq!(found[0].typed, "node_modules/");
        assert_eq!(found[0].look, Look::Folder);
        let (found, _) = suggestions(Some("thu"), Field::Exclusions);
        assert_eq!(found[0].typed, "Thumbs.db");
        let (found, _) = suggestions(Some("*.tm"), Field::Exclusions);
        assert_eq!(found[0].typed, "*.tmp");
        // Nothing typed (↓): all of them, then the groups.
        let (all, _) = suggestions(None, Field::Exclusions);
        assert!(all.iter().any(|s| s.typed == ".git/") && all.iter().any(|s| s.typed == "@code"));
        // The search field has none of them.
        assert!(!suggestions(None, Field::Search).0.iter().any(|s| s.typed == ".git/"));
    }

    /// A group of one's own is typed by its name without spaces.
    #[test]
    fn own_groups_by_their_code() {
        search_chips::save_group("Zwei Worte", &[crate::search_chips::ChipKind::Extension("x".into())]).unwrap();
        for field in [Field::Search, Field::Members] {
            let (found, _) = suggestions(Some("@zwei"), field);
            assert!(found.iter().any(|s| s.typed == "@ZweiWorte" && s.label == "Zwei Worte"), "{found:?}");
        }
    }
}

#[cfg(test)]
mod view_tests {
    use super::{ChipHelp, ChipHelpEvent, Field, Suggestion};
    use gpui_kit::component::input::{Input, InputState};
    use gpui_kit::{AppContext as _, Context, Entity, Focusable as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext, Window, div, px};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Harness {
        input: Entity<InputState>,
        help: Entity<ChipHelp>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let field = div().relative().w(px(300.)).child(Input::new(&self.input)).child(self.help.clone());
            div().size_full().child(super::keys(field, &self.help))
        }
    }

    fn mount(cx: &mut TestAppContext, field: Field) -> (Entity<Harness>, Rc<RefCell<Vec<Suggestion>>>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let picked: Rc<RefCell<Vec<Suggestion>>> = Rc::default();
        let log = picked.clone();
        let (harness, cx) = cx.add_window_view(move |window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let help = cx.new(|cx| ChipHelp::new(&input, field, 380., window, cx));
            cx.subscribe(&help, move |_, _, event: &ChipHelpEvent, _| {
                let ChipHelpEvent::Pick(s) = event;
                log.borrow_mut().push(s.clone());
            })
            .detach();
            Harness { input, help }
        });
        let input = harness.read_with(cx, |h, _| h.input.clone());
        cx.update(|window, cx| input.update(cx, |i, cx| i.focus(window, cx)));
        cx.run_until_parked();
        (harness, picked, cx)
    }

    fn value(harness: &Entity<Harness>, cx: &mut VisualTestContext) -> String {
        harness.read_with(cx, |h, cx| h.input.read(cx).value().to_string())
    }

    /// Typing `@co` lists the groups, Tab takes the first: its word leaves
    /// the field, the pick is reported (drawn in a window never shown).
    #[gpui_kit::test]
    fn tab_takes_a_group(cx: &mut TestAppContext) {
        let (harness, picked, cx) = mount(cx, Field::Search);
        cx.simulate_input("rechnung @co");
        cx.run_until_parked();
        let help = harness.read_with(cx, |h, _| h.help.clone());
        assert_eq!(help.read_with(cx, |h, _| h.items()[0].typed.clone()), "@code");
        // The list is drawn below the field.
        harness.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(cx.debug_bounds("chip-help-0").is_some());
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert_eq!(picked.borrow().iter().map(|s| s.typed.clone()).collect::<Vec<_>>(), ["@code"]);
        assert_eq!(value(&harness, cx), "rechnung ");
        assert!(!help.read_with(cx, |h, _| h.is_open()));
    }

    /// ↓ in the empty field lists everything, ↓↓ Enter takes the third;
    /// Escape closes the list until the word changes; Enter without a
    /// choice is the field's own.
    #[gpui_kit::test]
    fn keys_choose_and_close(cx: &mut TestAppContext) {
        let (harness, picked, cx) = mount(cx, Field::Exclusions);
        let help = harness.read_with(cx, |h, _| h.help.clone());
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert!(help.read_with(cx, |h, _| h.items().len() > 10));
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        let third = picked.borrow()[0].typed.clone();
        assert_eq!(third, "target/");

        cx.simulate_input("thu");
        cx.run_until_parked();
        assert!(help.read_with(cx, |h, _| h.is_open() && h.selected().is_none()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!help.read_with(cx, |h, _| h.is_open()));
        cx.simulate_input("m");
        cx.run_until_parked();
        assert!(help.read_with(cx, |h, _| h.is_open()), "a changed word opens it again");
        // Nothing chosen: Enter is not taken by the list.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(picked.borrow().len(), 1);
        assert_eq!(value(&harness, cx), "thum");
    }

    /// In a group's members the pick replaces the word, as text – here
    /// by a click on it, which leaves the focus in the field.
    #[gpui_kit::test]
    fn members_get_the_text(cx: &mut TestAppContext) {
        let (harness, _, cx) = mount(cx, Field::Members);
        cx.simulate_input("*.h @aud");
        cx.run_until_parked();
        harness.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let row = cx.debug_bounds("chip-help-0").expect("list drawn");
        cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(value(&harness, cx), "*.h @audio ");
        let input = harness.read_with(cx, |h, _| h.input.clone());
        assert!(cx.update(|window, cx| input.focus_handle(cx).is_focused(window)));
    }
}

#[cfg(test)]
mod list_tests {
    use super::{Field, Look, suggestions};

    /// `&` offers the file lists there are – the keys' first –, with what
    /// they hold; `&f` those starting so.
    #[test]
    fn lists_are_suggested() {
        let dir = std::env::temp_dir().join(format!("platzwart-list-suggest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.jpg"), "x").unwrap();
        std::fs::write(dir.join("favoriten.filelist"), "a.jpg\n").unwrap();
        crate::marks::toggle(&[dir.join("a.jpg")], "3").unwrap();
        let tree = platzwart_core::scan(&dir).unwrap();
        crate::marks::learn_from_tree(&tree.view(platzwart_core::ALL));

        let (found, preselect) = suggestions(Some("&"), Field::Search);
        let typed: Vec<&str> = found.iter().map(|s| s.typed.as_str()).collect();
        assert!(preselect);
        let (three, favourites) = (typed.iter().position(|t| *t == "&3"), typed.iter().position(|t| *t == "&favoriten"));
        assert!(three.is_some() && favourites.is_some() && three < favourites, "the keys' lists first: {typed:?}");
        let three = &found[three.unwrap()];
        assert_eq!((three.label.as_str(), three.look), ("3.filelist", Look::List));
        assert!(three.detail.contains("[3]"), "{}", three.detail);
        let (found, _) = suggestions(Some("&fa"), Field::Exclusions);
        assert_eq!(found.iter().map(|s| s.typed.as_str()).collect::<Vec<_>>(), ["&favoriten"]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
