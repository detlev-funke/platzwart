//! The search terms of the expanded search, built like the exclusions: one
//! field with chips, where any term is enough for a match.
//!
//! Enter turns the typed text into a term chip; `*.pdf`, `folder/` and
//! `@code` become the search field's chips (shown here too) as soon as they
//! are finished with a space – or with Enter. Backspace in the empty field
//! removes the last chip. Clicking a chip switches it off or on, × removes
//! it. While typing, a list below suggests groups and extensions (see
//! `chip_help`). The text still being typed counts as a term already.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::chip_help::{self, ChipHelp, ChipHelpEvent};
use crate::search_chips::{self, Chip, ChipKind, ChipText as _};

pub enum SearchTermsEvent {
    /// The terms or the text being typed changed; `now`: search at once (Enter).
    Changed { now: bool },
    /// A chip of the search field was typed or picked.
    Chip(ChipKind),
    /// The search field's chip `ix` was clicked.
    ToggleChip(usize),
    /// The search field's chip `ix` is to go.
    RemoveChip(usize),
}

impl EventEmitter<SearchTermsEvent> for SearchTerms {}

/// One search term; switched off it does not count.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Term {
    text: String,
    on: bool,
}

pub struct SearchTerms {
    terms: Vec<Term>,
    /// The search field's chips, as the app has them: shown in front.
    chips: Vec<Chip>,
    input: Entity<InputState>,
    /// The typing help below the field.
    help: Entity<ChipHelp>,
    _subscriptions: Vec<Subscription>,
}

impl SearchTerms {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Search term …")));
        let help = cx.new(|cx| ChipHelp::new(&input, chip_help::Field::Search, 440., window, cx));
        let subscriptions = vec![
            cx.subscribe(&help, |_, _, event: &ChipHelpEvent, cx| {
                let ChipHelpEvent::Pick(pick) = event;
                if let Some(kind) = search_chips::parse(&pick.typed) {
                    cx.emit(SearchTermsEvent::Chip(kind));
                }
            }),
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.take_chips(false, window, cx),
                InputEvent::PressEnter { .. } => this.take_chips(true, window, cx),
                _ => {}
            }),
        ];
        Self { terms: Vec::new(), chips: Vec::new(), input, help, _subscriptions: subscriptions }
    }

    /// The terms that count: those switched on and the text being typed.
    pub fn values(&self, cx: &App) -> Vec<String> {
        let typed = self.input.read(cx).value().trim().to_string();
        let mut values: Vec<String> = self.terms.iter().filter(|t| t.on).map(|t| t.text.clone()).collect();
        if !typed.is_empty() && !values.contains(&typed) {
            values.push(typed);
        }
        values
    }

    /// The search field's chips, to show in front of the terms.
    pub fn set_chips(&mut self, chips: &[Chip], cx: &mut Context<Self>) {
        if self.chips != chips {
            self.chips = chips.to_vec();
            cx.notify();
        }
    }

    /// The text being typed, or else the first term (for the single search line).
    pub fn first(&self, cx: &App) -> String {
        let typed = self.input.read(cx).value().trim().to_string();
        if typed.is_empty() { self.terms.iter().find(|t| t.on).map(|t| t.text.clone()).unwrap_or_default() } else { typed }
    }

    /// Takes over the single search line's text, if there is nothing here yet.
    pub fn take_over(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.terms.is_empty() && self.input.read(cx).value().is_empty() && !text.trim().is_empty() {
            self.input.update(cx, |i, cx| i.set_value(text.to_string(), window, cx));
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| i.focus(window, cx));
    }

    /// The terms, each on or off, and the text being typed (to hand over).
    pub fn state(&self, cx: &App) -> (Vec<(String, bool)>, String) {
        (self.terms.iter().map(|t| (t.text.clone(), t.on)).collect(), self.input.read(cx).value().to_string())
    }

    /// Back to what `state` gave (handed over); no search starts by it.
    pub fn restore(&mut self, terms: Vec<(String, bool)>, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.terms = terms.into_iter().map(|(text, on)| Term { text, on }).collect();
        self.input.update(cx, |i, cx| i.set_value(typed.to_string(), window, cx));
        cx.notify();
    }

    /// All terms and the typed text go (the search's "Reset").
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terms.clear();
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        cx.notify();
    }

    /// Finished chip words leave the text; with `enter` all of them, and
    /// what is left becomes a term.
    fn take_chips(&mut self, enter: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let (chips, rest) = search_chips::take_chips(&text, enter);
        let taken = !chips.is_empty();
        for kind in chips {
            cx.emit(SearchTermsEvent::Chip(kind));
        }
        if enter {
            self.add_term(rest.trim());
            self.input.update(cx, |i, cx| i.set_value("", window, cx));
        } else if taken {
            self.input.update(cx, |i, cx| i.set_value(rest, window, cx));
        }
        cx.emit(SearchTermsEvent::Changed { now: enter });
        cx.notify();
    }

    /// Pasted text of several parts (any whitespace between them): each
    /// part becomes a term, or a chip of the search field; whether it was
    /// taken (otherwise the field inserts it as usual).
    pub fn paste(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let parts = search_chips::pasted_parts(text, false);
        if parts.len() < 2 {
            return false;
        }
        for part in parts {
            match search_chips::parse(&part) {
                Some(kind) => cx.emit(SearchTermsEvent::Chip(kind)),
                None => self.add_term(&part),
            }
        }
        cx.emit(SearchTermsEvent::Changed { now: true });
        cx.notify();
        true
    }

    /// A term, switched on if it is there already.
    fn add_term(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.terms.iter_mut().find(|t| t.text == text) {
            Some(term) => term.on = true,
            None => self.terms.push(Term { text: text.to_string(), on: true }),
        }
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(term) = self.terms.get_mut(ix) {
            term.on = !term.on;
            cx.emit(SearchTermsEvent::Changed { now: true });
            cx.notify();
        }
    }

    fn remove(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.terms.len() {
            self.terms.remove(ix);
            cx.emit(SearchTermsEvent::Changed { now: true });
            cx.notify();
        }
    }

    /// Backspace in the empty field: the last term goes, else the last chip.
    fn remove_last(&mut self, cx: &mut Context<Self>) {
        if !self.terms.is_empty() {
            self.remove(self.terms.len() - 1, cx);
        } else if !self.chips.is_empty() {
            cx.emit(SearchTermsEvent::RemoveChip(self.chips.len() - 1));
        }
    }

    fn render_term(&self, ix: usize, term: &Term, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (color, muted) = (theme.foreground, theme.muted_foreground);
        let on = term.on;
        chip_frame(("term", ix), on, color, muted)
            .debug_selector(move || format!("term-{ix}"))
            .tooltip(move |window, cx| {
                let state = if on { tr!("On – click to switch off") } else { tr!("Off – click to switch on") };
                let text = format!("{}\n{state}", tr!("Search term – one of them is enough"));
                gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
            .child(Icon::new(IconName::Search).xsmall().text_color(muted))
            .child(term.text.clone())
            .child(remove_button(("term-remove", ix), muted, color).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.remove(ix, cx);
            })))
            .into_any_element()
    }

    /// The search field's chip `ix`, as it looks there.
    fn render_chip(&self, ix: usize, chip: &Chip, cx: &mut Context<Self>) -> AnyElement {
        let look = chip_help::Look::of(&chip.kind);
        let (color, muted) = (look.color(), cx.theme().muted_foreground);
        let (on, explain) = (chip.on, chip.kind.explain());
        chip_frame(("term-chip", ix), on, color, muted)
            .debug_selector(move || format!("term-chip-{ix}"))
            .tooltip(move |window, cx| {
                let state = if on { tr!("On – click to switch off") } else { tr!("Off – click to switch on") };
                gpui_kit::component::tooltip::Tooltip::new(format!("{explain}\n{state}")).build(window, cx)
            })
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(SearchTermsEvent::ToggleChip(ix))))
            .child(Icon::new(look.icon()).xsmall().text_color(if on { color } else { muted }))
            .child(chip.kind.label())
            .child(remove_button(("term-chip-remove", ix), muted, color).on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(SearchTermsEvent::RemoveChip(ix));
            })))
            .into_any_element()
    }

    #[cfg(test)]
    fn terms(&self) -> Vec<(String, bool)> {
        self.terms.iter().map(|t| (t.text.clone(), t.on)).collect()
    }
}

/// A chip's frame: colored when on, struck through when off.
fn chip_frame(id: impl Into<ElementId>, on: bool, color: Hsla, muted: Hsla) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_shrink_0()
        .gap_1()
        .pl_1()
        .pr_0p5()
        .rounded_md()
        .border_1()
        .text_xs()
        .cursor_pointer()
        .map(|this| {
            if on {
                this.border_color(color.opacity(0.45)).bg(color.opacity(0.08))
            } else {
                this.border_color(muted.opacity(0.3)).text_color(muted).line_through()
            }
        })
}

fn remove_button(id: impl Into<ElementId>, muted: Hsla, color: Hsla) -> Stateful<Div> {
    div().id(id).px_0p5().text_color(muted).hover(move |s| s.text_color(color)).child("×")
}

impl Render for SearchTerms {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let chips: Vec<AnyElement> = self.chips.clone().iter().enumerate().map(|(ix, c)| self.render_chip(ix, c, cx)).collect();
        let terms: Vec<AnyElement> = self.terms.clone().iter().enumerate().map(|(ix, t)| self.render_term(ix, t, cx)).collect();
        let input_empty = self.input.read(cx).value().is_empty();
        // A single line would glue a pasted list together.
        let this = cx.entity().downgrade();
        let input = Input::new(&self.input).small().appearance(false).on_paste(move |item, _, cx| {
            item.text().is_some_and(|text| this.update(cx, |this, cx| this.paste(&text, cx)).unwrap_or(false))
        });
        let field = h_flex()
            .id("terms-field")
            .relative()
            .flex_wrap()
            .items_start()
            .content_start()
            .gap_1()
            .p_1p5()
            .min_h(px(84.))
            .rounded_md()
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "backspace" && input_empty && !(this.terms.is_empty() && this.chips.is_empty()) {
                    this.remove_last(cx);
                    cx.stop_propagation();
                }
            }))
            .children(chips)
            .children(terms)
            .child(div().flex_1().min_w(px(160.)).child(input))
            .child(self.help.clone());
        // Up, Down, Enter, Tab and Escape reach the list below first.
        let field = chip_help::keys(field, &self.help);
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_3()
                    .child(div().flex_shrink_0().text_sm().child(tr!("Search terms")))
                    // How to type them, short, in the same line.
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(tr!("Enter adds one, any is enough · *.ext · folder/ · @group · &list – ↓ lists suggestions")),
                    ),
            )
            .child(field)
    }
}

#[cfg(test)]
mod tests {
    use super::{SearchTerms, SearchTermsEvent};
    use crate::search_chips::{Chip, ChipKind};
    use gpui_kit::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Debug, PartialEq)]
    enum Seen {
        Changed(bool),
        Chip(ChipKind),
        Toggle(usize),
        Remove(usize),
    }

    fn mount(cx: &mut TestAppContext) -> (Entity<SearchTerms>, Rc<RefCell<Vec<Seen>>>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let seen: Rc<RefCell<Vec<Seen>>> = Rc::default();
        let (terms, cx) = cx.add_window_view(SearchTerms::new);
        let log = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(&terms, move |_, event: &SearchTermsEvent, _| {
                log.borrow_mut().push(match event {
                    SearchTermsEvent::Changed { now } => Seen::Changed(*now),
                    SearchTermsEvent::Chip(kind) => Seen::Chip(kind.clone()),
                    SearchTermsEvent::ToggleChip(ix) => Seen::Toggle(*ix),
                    SearchTermsEvent::RemoveChip(ix) => Seen::Remove(*ix),
                });
            })
            .detach();
        });
        cx.update(|window, cx| terms.update(cx, |t, cx| t.focus(window, cx)));
        cx.run_until_parked();
        (terms, seen, cx)
    }

    fn chips(seen: &Rc<RefCell<Vec<Seen>>>) -> Vec<ChipKind> {
        seen.borrow().iter().filter_map(|s| if let Seen::Chip(k) = s { Some(k.clone()) } else { None }).collect()
    }

    /// Typed as in the exclusions (in a window never shown): Enter makes a
    /// term, `@code` and a space a chip of the search field, the text
    /// being typed counts at once; a click switches a term off.
    #[gpui_kit::test]
    fn typing_makes_terms_and_chips(cx: &mut TestAppContext) {
        let (terms, seen, cx) = mount(cx);
        cx.simulate_input("Müller, Hans");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(terms.read_with(cx, |t, _| t.terms()), [("Müller, Hans".to_string(), true)]);
        assert!(seen.borrow().contains(&Seen::Changed(true)));

        cx.simulate_input("@code ");
        cx.run_until_parked();
        assert_eq!(chips(&seen), [ChipKind::Group("code")]);
        cx.simulate_input("angebot");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| terms.read(cx).values(cx)), ["Müller, Hans", "angebot"]);
        // Enter takes chips and the rest at once.
        cx.simulate_input(" *.pdf");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(chips(&seen), [ChipKind::Group("code"), ChipKind::Extension("pdf".into())]);
        assert_eq!(terms.read_with(cx, |t, _| t.terms()).len(), 2);

        // Drawn: a click on the first term switches it off.
        click(cx, "term-0");
        assert_eq!(terms.read_with(cx, |t, _| t.terms())[0], ("Müller, Hans".to_string(), false));
        assert_eq!(cx.update(|_, cx| terms.read(cx).values(cx)), ["angebot"]);
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let point = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} drawn")).center();
        cx.simulate_mouse_down(point, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(point, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    }

    /// Handed over and taken back: the terms with their state and the
    /// text being typed – without a search being asked for.
    #[gpui_kit::test]
    fn state_handed_over(cx: &mut TestAppContext) {
        let (terms, seen, cx) = mount(cx);
        cx.simulate_input("rechnung");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("mahn");
        cx.run_until_parked();
        click(cx, "term-0");
        let state = cx.update(|_, cx| terms.read(cx).state(cx));
        assert_eq!(state, (vec![("rechnung".to_string(), false)], "mahn".to_string()));

        cx.update(|window, cx| terms.update(cx, |t, cx| t.clear(window, cx)));
        cx.run_until_parked();
        let before = seen.borrow().len();
        cx.update(|window, cx| terms.update(cx, |t, cx| t.restore(state.0.clone(), &state.1, window, cx)));
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| terms.read(cx).state(cx)), state);
        assert_eq!(cx.update(|_, cx| terms.read(cx).values(cx)), ["mahn"]);
        assert_eq!(seen.borrow().len(), before, "no search asked for");
    }

    /// Pasted, a list comes apart at any whitespace: every part a term or
    /// a chip; a single word is pasted into the field as usual (through
    /// the test platform's own clipboard, not the system's).
    #[gpui_kit::test]
    fn pasting_a_list_makes_terms(cx: &mut TestAppContext) {
        let (terms, seen, cx) = mount(cx);
        let paste = |cx: &mut VisualTestContext, text: &str| {
            cx.update(|_, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_string())));
            cx.dispatch_action(gpui_kit::component::input::Paste);
            cx.run_until_parked();
        };
        paste(cx, "rechnung angebot\r\nmahnung\t*.pdf\n\"Müller Hans\"\n");
        let on = |text: &str| (text.to_string(), true);
        assert_eq!(terms.read_with(cx, |t, _| t.terms()), [on("rechnung"), on("angebot"), on("mahnung"), on("Müller Hans")]);
        assert_eq!(chips(&seen), [ChipKind::Extension("pdf".into())]);
        assert!(seen.borrow().contains(&Seen::Changed(true)));
        assert_eq!(cx.update(|_, cx| terms.read(cx).state(cx)).1, "", "nothing glued into the field");

        paste(cx, "einzeln\n");
        assert_eq!(terms.read_with(cx, |t, _| t.terms()).len(), 4);
        assert_eq!(cx.update(|_, cx| terms.read(cx).state(cx)).1, "einzeln");
    }

    /// Backspace in the empty field takes the last term, then the last of
    /// the search field's chips; the chips shown report clicks.
    #[gpui_kit::test]
    fn backspace_and_chips(cx: &mut TestAppContext) {
        let (terms, seen, cx) = mount(cx);
        cx.update(|_, cx| {
            terms.update(cx, |t, cx| t.set_chips(&[Chip { kind: ChipKind::Group("img"), on: true }], cx));
        });
        cx.simulate_input("rechnung");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        assert!(terms.read_with(cx, |t, _| t.terms()).is_empty());
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        assert!(seen.borrow().contains(&Seen::Remove(0)));
        click(cx, "term-chip-0");
        assert!(seen.borrow().contains(&Seen::Toggle(0)));
    }
}
