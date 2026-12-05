//! The search field of a window as an entity of its own: what is typed (the
//! line, or the terms of the expanded search), the chips, the options – and
//! the [`SearchOptions`] all that asks for. The window runs the search and
//! shows the matches; [`SearchBarEvent::Changed`] tells it when.
//!
//! [`SearchSnapshot`] is all of it, to put back as it was: [Esc] puts it
//! aside and back, the handover takes it to the next Platzwart (see
//! `crate::handover`).

use std::path::PathBuf;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::*;
use platzwart_core::search::SearchOptions;

use crate::chip_help::{self, ChipHelp, ChipHelpEvent};
use crate::dialog_choices::{Choice, Choices, Kind, WithChoices as _};
use crate::handover;
use crate::search_chips::{self, Chip, ChipKind};
use crate::search_terms::{SearchTerms, SearchTermsEvent};

/// What the search asks for changed.
pub enum SearchBarEvent {
    /// Search again: `now`, or after a moment (while typing).
    Changed { now: bool },
}

impl EventEmitter<SearchBarEvent> for SearchBar {}

/// The options of the expanded search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchFlags {
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub contents: bool,
}

/// Everything the search field holds, to put back as it was.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchSnapshot {
    /// The single search line.
    pub line: String,
    /// The expanded search is open.
    pub expanded: bool,
    /// Its terms, each on or off, and the text being typed there.
    pub terms: Vec<(String, bool)>,
    pub typed: String,
    pub chips: Vec<Chip>,
    pub flags: SearchFlags,
}

impl SearchSnapshot {
    /// As the handover file writes it, with the folder a search ran in
    /// (`scope`, see [`handover::Search::scope`]).
    pub fn to_handover(&self, scope: Option<Option<PathBuf>>) -> handover::Search {
        handover::Search {
            line: self.line.clone(),
            expanded: self.expanded,
            terms: self.terms.clone(),
            typed: self.typed.clone(),
            chips: self.chips.iter().map(|c| (c.kind.label(), c.on)).collect(),
            regex: self.flags.regex,
            case_sensitive: self.flags.case_sensitive,
            whole_word: self.flags.whole_word,
            contents: self.flags.contents,
            scope,
        }
    }

    /// What the handover file brought (chips no longer understood are left out).
    pub fn from_handover(search: &handover::Search) -> Self {
        SearchSnapshot {
            line: search.line.clone(),
            expanded: search.expanded,
            terms: search.terms.clone(),
            typed: search.typed.clone(),
            chips: search.chips.iter().filter_map(|(label, on)| ChipKind::parse(label).map(|kind| Chip { kind, on: *on })).collect(),
            flags: SearchFlags {
                regex: search.regex,
                case_sensitive: search.case_sensitive,
                whole_word: search.whole_word,
                contents: search.contents,
            },
        }
    }
}

pub struct SearchBar {
    /// The single search line.
    pub line: Entity<InputState>,
    /// The search terms of the expanded search.
    pub terms: Entity<SearchTerms>,
    /// The typing help below the search line.
    pub help: Entity<ChipHelp>,
    pub flags: SearchFlags,
    pub expanded: bool,
    /// Chips in the search field: extensions, folders, type groups, lists.
    pub chips: Vec<Chip>,
    _subscriptions: Vec<Subscription>,
}

impl SearchBar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let line = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Search (* and ? allowed)")));
        let help = cx.new(|cx| ChipHelp::new(&line, chip_help::Field::Search, 440., window, cx));
        let terms = cx.new(|cx| SearchTerms::new(window, cx));
        let _subscriptions = vec![
            cx.subscribe_in(&line, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.take_chips(false, window, cx);
                    cx.emit(SearchBarEvent::Changed { now: false });
                }
                InputEvent::PressEnter { .. } => {
                    this.take_chips(true, window, cx);
                    cx.emit(SearchBarEvent::Changed { now: true });
                }
                _ => {}
            }),
            cx.subscribe_in(&terms, window, |this, _, event: &SearchTermsEvent, _, cx| match event {
                SearchTermsEvent::Changed { now } => cx.emit(SearchBarEvent::Changed { now: *now }),
                // `@code`, `*.pdf` and `folder/` there are the search field's chips.
                SearchTermsEvent::Chip(kind) => this.add_chip(kind.clone(), cx),
                SearchTermsEvent::ToggleChip(ix) => this.toggle_chip(*ix, cx),
                SearchTermsEvent::RemoveChip(ix) => this.remove_chip(*ix, cx),
            }),
            // A suggestion taken below the search line becomes a chip.
            cx.subscribe(&help, |this, _, event: &ChipHelpEvent, cx| {
                let ChipHelpEvent::Pick(pick) = event;
                if let Some(kind) = ChipKind::parse(&pick.typed) {
                    this.add_chip(kind, cx);
                }
            }),
        ];
        SearchBar { line, terms, help, flags: SearchFlags::default(), expanded: false, chips: Vec::new(), _subscriptions }
    }

    /// What the field asks for: the terms (of the line, or of the expanded
    /// search), the options, the extensions and folders of the chips.
    pub fn options(&self, cx: &App) -> SearchOptions {
        let (extensions, folders) = search_chips::filters(&self.chips);
        let terms = if self.expanded { self.terms.read(cx).values(cx) } else { vec![self.line.read(cx).value().to_string()] };
        SearchOptions {
            terms,
            regex: self.flags.regex,
            case_sensitive: self.flags.case_sensitive,
            whole_word: self.flags.whole_word,
            contents: self.flags.contents,
            extensions,
            folders,
        }
    }

    /// The lists among the chips (`&1`): only the files on them are searched.
    pub fn lists(&self) -> Vec<String> {
        search_chips::lists(&self.chips)
    }

    /// Whether anything is typed or a chip is set.
    pub fn is_set(&self, cx: &App) -> bool {
        let typed = if self.expanded {
            let (terms, typed) = self.terms.read(cx).state(cx);
            !terms.is_empty() || !typed.is_empty()
        } else {
            !self.line.read(cx).value().is_empty()
        };
        typed || !self.chips.is_empty()
    }

    /// Whether the single line holds a term.
    pub fn has_text(&self, cx: &App) -> bool {
        !self.line.read(cx).value().trim().is_empty()
    }

    /// Everything the field holds.
    pub fn snapshot(&self, cx: &App) -> SearchSnapshot {
        let (terms, typed) = self.terms.read(cx).state(cx);
        SearchSnapshot {
            line: self.line.read(cx).value().to_string(),
            expanded: self.expanded,
            terms,
            typed,
            chips: self.chips.clone(),
            flags: self.flags,
        }
    }

    /// Puts `snapshot` back. Quietly: the window decides when to search.
    pub fn restore(&mut self, snapshot: SearchSnapshot, window: &mut Window, cx: &mut Context<Self>) {
        self.flags = snapshot.flags;
        self.expanded = snapshot.expanded;
        self.chips = snapshot.chips;
        self.line.update(cx, |input, cx| input.set_value(snapshot.line, window, cx));
        self.terms.update(cx, |terms, cx| terms.restore(snapshot.terms, &snapshot.typed, window, cx));
        cx.notify();
    }

    /// Empties the line, the terms and the chips; the options stay.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chips.clear();
        self.line.update(cx, |input, cx| input.set_value("", window, cx));
        self.terms.update(cx, |terms, cx| terms.clear(window, cx));
        cx.notify();
    }

    /// Finished words of the line that are chips (`*.pdf`, `folder/`,
    /// `@code`) leave the text and become chips.
    fn take_chips(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.line.read(cx).value().to_string();
        let (chips, rest) = search_chips::take_chips(&text, all);
        if chips.is_empty() {
            return;
        }
        self.put_chips(chips, cx);
        self.line.update(cx, |input, cx| input.set_value(rest, window, cx));
    }

    /// Typed chips join the field – switched on, if they are there already.
    pub fn put_chips(&mut self, chips: Vec<ChipKind>, cx: &mut Context<Self>) {
        if chips.is_empty() {
            return;
        }
        for kind in chips {
            match self.chips.iter_mut().find(|c| c.kind == kind) {
                Some(chip) => chip.on = true,
                None => self.chips.push(Chip { kind, on: true }),
            }
        }
        cx.notify();
    }

    pub fn add_chip(&mut self, kind: ChipKind, cx: &mut Context<Self>) {
        self.put_chips(vec![kind], cx);
        cx.emit(SearchBarEvent::Changed { now: true });
    }

    pub fn toggle_chip(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(chip) = self.chips.get_mut(ix) {
            chip.on = !chip.on;
            cx.emit(SearchBarEvent::Changed { now: true });
            cx.notify();
        }
    }

    pub fn remove_chip(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.chips.len() {
            self.chips.remove(ix);
            cx.emit(SearchBarEvent::Changed { now: true });
            cx.notify();
        }
    }

    /// Switches an option; the window decides whether to search again.
    pub fn toggle_flag(&mut self, flag: fn(&mut SearchFlags) -> &mut bool, cx: &mut Context<Self>) {
        let value = flag(&mut self.flags);
        *value = !*value;
        cx.notify();
    }

    /// Asks for a name, then saves the switched-on chips as a group of one's
    /// own; in the field, the group's chip takes their place.
    pub fn ask_group_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Name of the group")));
        let weak = cx.entity().downgrade();
        // Without a name the dialog stays.
        let save = {
            let input = input.clone();
            move |window: &mut Window, cx: &mut App| {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() {
                    return;
                }
                weak.update(cx, |this, cx| this.save_group(&name, cx)).ok();
                window.close_dialog(cx);
            }
        };
        let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::checked(tr!("Save"), Kind::Plain, save)], 1, cx);
        let saved: Vec<String> = self.chips.iter().filter(|c| c.on).map(|c| c.kind.label()).collect();
        let saved = saved.join(", ");
        let dialog_input = input.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(tr!("Save as group"))
                .w(px(440.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&dialog_input))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(saved.clone())),
                )
                .choices(&choices, window, cx)
        });
        window.focus(&input.focus_handle(cx), cx);
    }

    fn save_group(&mut self, name: &str, cx: &mut Context<Self>) {
        let on: Vec<ChipKind> = self.chips.iter().filter(|c| c.on).map(|c| c.kind.clone()).collect();
        let Some(group) = search_chips::save_group(name, &on) else { return };
        let at = self.chips.iter().position(|c| c.on).unwrap_or(0);
        self.chips.retain(|c| !c.on && c.kind != group);
        self.chips.insert(at.min(self.chips.len()), Chip { kind: group, on: true });
        cx.emit(SearchBarEvent::Changed { now: true });
        cx.notify();
    }

    /// Chips of one's own groups that are gone leave the field.
    pub fn drop_gone_groups(&mut self, cx: &mut Context<Self>) {
        let names: Vec<String> = search_chips::own_groups().into_iter().map(|g| g.name).collect();
        self.chips.retain(|c| !matches!(&c.kind, ChipKind::Own(name) if !names.contains(name)));
        cx.notify();
    }

    /// A list pasted into the search line (on lines of their own or between
    /// tabs) opens the search terms, one term per part – the single line
    /// would glue them together. Spaces alone stay: the line is one term.
    pub fn paste(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !text.trim().contains(['\n', '\r', '\t']) || search_chips::pasted_parts(text, false).len() < 2 {
            return false;
        }
        if !self.expanded {
            self.toggle_expanded(window, cx);
        }
        self.terms.update(cx, |terms, cx| terms.paste(text, cx))
    }

    pub fn toggle_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded = !self.expanded;
        if self.expanded {
            // The single line's text goes over to the terms.
            let line = self.line.read(cx).value().to_string();
            self.terms.update(cx, |t, cx| {
                t.take_over(&line, window, cx);
                t.focus(window, cx);
            });
            self.line.update(cx, |t, cx| t.set_value("", window, cx));
        } else {
            let first = self.terms.read(cx).first(cx);
            self.line.update(cx, |t, cx| t.set_value(first, window, cx));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{SearchFlags, SearchSnapshot};
    use crate::search_chips::{Chip, ChipKind};
    use std::path::PathBuf;

    /// The handover's form and back again, unchanged.
    #[test]
    fn snapshot_through_the_handover() {
        let snapshot = SearchSnapshot {
            line: "bericht".into(),
            expanded: true,
            terms: vec![("2026".into(), true), ("alt".into(), false)],
            typed: "ent".into(),
            chips: vec![Chip { kind: ChipKind::parse("*.pdf").unwrap(), on: true }, Chip { kind: ChipKind::parse("src/").unwrap(), on: false }],
            flags: SearchFlags { regex: false, case_sensitive: true, whole_word: false, contents: true },
        };
        let scope = Some(Some(PathBuf::from(r"D:\Daten")));
        let search = snapshot.to_handover(scope.clone());
        assert_eq!(search.scope, scope);
        assert_eq!(SearchSnapshot::from_handover(&search), snapshot);
    }
}

