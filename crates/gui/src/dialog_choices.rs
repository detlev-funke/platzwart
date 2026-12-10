//! The buttons at a dialog's foot, one of them active: it is the only one
//! drawn filled, and it is what Enter does. At first that is the dialog's
//! main action – with the focus on it, or (beside a text field) with the
//! focus in the field, where Enter does the main action too, as in Windows'
//! dialogs. ← and → (and Tab) give the focus to another button, which then
//! is the active one; Enter or Space does it. A click runs a button
//! directly; Esc closes the dialog. Shift+Enter is Enter here – except in a
//! text area, where it breaks the line.
//!
//! Without this a dialog's Enter did "OK" while the focus ring could sit on
//! "Cancel" – what was marked and what happened differed.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::actions::Confirm;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{AlertDialog, Dialog};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// What a button does to things.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Deletes or otherwise destroys: red.
    Danger,
    /// Anything else, "Cancel" too.
    Plain,
}

/// What a button runs.
type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// What a button does.
#[derive(Clone)]
enum Action {
    /// Closes the dialog.
    Close,
    /// Closes the dialog, then this.
    Then(Run),
    /// This, which closes the dialog itself – unless something is missing
    /// or wrong: then the dialog stays.
    Checked(Run),
}

pub struct Choice {
    label: SharedString,
    kind: Kind,
    icon: Option<IconName>,
    tooltip: Option<SharedString>,
    action: Action,
    /// Set apart on the left, away from the others (a less usual way out).
    apart: bool,
}

impl Choice {
    fn with(label: impl Into<SharedString>, kind: Kind, action: Action) -> Self {
        Self { label: label.into(), kind, icon: None, tooltip: None, action, apart: false }
    }

    /// Closes the dialog, then runs `run`.
    pub fn new(label: impl Into<SharedString>, kind: Kind, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self::with(label, kind, Action::Then(Rc::new(run)))
    }

    /// Runs `run`, which checks what was entered and closes the dialog
    /// itself (`window.close_dialog`) when it is fine.
    pub fn checked(label: impl Into<SharedString>, kind: Kind, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self::with(label, kind, Action::Checked(Rc::new(run)))
    }

    /// Only closes the dialog ("Cancel", "Close").
    pub fn cancel(label: impl Into<SharedString>) -> Self {
        Self::with(label, Kind::Plain, Action::Close)
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn apart(mut self) -> Self {
        self.apart = true;
        self
    }
}

/// The buttons, in the order shown, and which is the main action.
pub struct Choices {
    choices: Vec<Choice>,
    focus: Vec<FocusHandle>,
    main: usize,
    /// The main action takes the focus when the dialog opens (not beside a
    /// text field, which keeps it).
    take_focus: bool,
    /// The dialog has been built once (the focus set then).
    built: Cell<bool>,
}

impl Choices {
    /// For a dialog without text fields: the main action gets the focus.
    pub fn new(choices: Vec<Choice>, main: usize, cx: &mut App) -> Rc<Self> {
        Self::make(choices, main, true, cx)
    }

    /// For a dialog with text fields: the focus stays in the field; Enter
    /// there does the main action, which is drawn active.
    pub fn beside_input(choices: Vec<Choice>, main: usize, cx: &mut App) -> Rc<Self> {
        Self::make(choices, main, false, cx)
    }

    fn make(choices: Vec<Choice>, main: usize, take_focus: bool, cx: &mut App) -> Rc<Self> {
        bind_shift_enter(cx);
        let focus = choices.iter().map(|_| cx.focus_handle()).collect();
        let main = main.min(choices.len().saturating_sub(1));
        Rc::new(Self { choices, focus, main, take_focus, built: Cell::new(false) })
    }

    /// The main action active – right after the dialog is opened, and again
    /// when it is built the first time. Otherwise the dialog would give the
    /// focus to its first button – perhaps "Cancel", or "Delete for good".
    pub fn focus_main(&self, window: &mut Window, cx: &mut App) {
        if let Some(focus) = self.focus.get(self.main).filter(|_| self.take_focus) {
            focus.focus(window, cx);
        }
    }

    /// For the dialog's builder: [`Self::focus_main`] the first time.
    fn built(&self, window: &mut Window, cx: &mut App) {
        if !self.built.replace(true) {
            self.focus_main(window, cx);
        }
    }

    /// The button with the focus (and its ring), if one has it.
    pub fn focused(&self, window: &Window) -> Option<usize> {
        self.focus.iter().position(|f| f.is_focused(window))
    }

    /// The button active now: the one with the focus, else the main action.
    pub fn active(&self, window: &Window) -> usize {
        self.focused(window).unwrap_or(self.main)
    }

    /// Does what button `ix` stands for – closing the dialog as it says.
    pub fn run(&self, ix: usize, window: &mut Window, cx: &mut App) {
        match self.choices.get(ix).map(|c| c.action.clone()) {
            None => {}
            Some(Action::Close) => window.close_dialog(cx),
            Some(Action::Then(run)) => {
                window.close_dialog(cx);
                run(window, cx);
            }
            Some(Action::Checked(run)) => run(window, cx),
        }
    }

    /// The active one one further (`delta` -1: to the left), not past the ends.
    fn step(&self, delta: isize, window: &mut Window, cx: &mut App) {
        let next = (self.active(window) as isize + delta).clamp(0, self.focus.len() as isize - 1) as usize;
        self.focus[next].focus(window, cx);
    }

    /// The row of buttons, for the dialog's footer.
    fn footer(self: &Rc<Self>, window: &Window) -> impl IntoElement + use<> {
        let active = self.active(window);
        let button = |ix: usize| {
            let choice = &self.choices[ix];
            let on = ix == active;
            let button = Button::new(("dialog-choice", ix)).track_focus(&self.focus[ix]).label(choice.label.clone());
            let button = match (choice.kind, on) {
                (Kind::Danger, true) => button.danger(),
                (Kind::Danger, false) => button.danger().outline(),
                (Kind::Plain, true) => button.primary(),
                (Kind::Plain, false) => button,
            };
            let this = self.clone();
            let button = button
                .when_some(choice.icon, |b, icon| b.icon(Icon::new(icon)))
                .when_some(choice.tooltip.clone(), |b, tip| b.tooltip(tip))
                .on_click(move |_, window, cx| this.run(ix, window, cx));
            div().debug_selector(move || format!("dialog-choice-{ix}")).child(button)
        };
        let (apart, rest): (Vec<usize>, Vec<usize>) = (0..self.choices.len()).partition(|&ix| self.choices[ix].apart);
        let (keys, enter) = (self.clone(), self.clone());
        h_flex()
            .w_full()
            .gap_2()
            .children(apart.into_iter().map(button))
            .child(div().flex_1())
            .children(rest.into_iter().map(button))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if k.modifiers.modified() {
                    return;
                }
                match k.key.as_str() {
                    "left" => keys.step(-1, window, cx),
                    "right" => keys.step(1, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            })
            // Enter on a button: that button – not the dialog's "OK".
            .on_action(move |_: &Confirm, window, cx| {
                let ix = enter.active(window);
                enter.run(ix, window, cx);
            })
    }

    /// Enter elsewhere in the dialog (in a text field, say): the active
    /// button, which is the main action then.
    fn on_ok(self: &Rc<Self>) -> impl Fn(&ClickEvent, &mut Window, &mut App) -> bool + 'static {
        let this = self.clone();
        move |_, window, cx| {
            let ix = this.active(window);
            this.run(ix, window, cx);
            false
        }
    }
}

/// Shift+Enter in a dialog does what Enter does: who deletes for good with
/// Shift+Del often still holds Shift for the Enter after it. Bound as Enter
/// is (`Confirm` in the dialog), so it reaches the active button. A text
/// area keeps Shift+Enter as its line break – its own binding lies deeper
/// and comes first –, a one-line field passes it on, as it passes Enter.
fn bind_shift_enter(cx: &mut App) {
    struct Bound;
    impl Global for Bound {}
    if cx.has_global::<Bound>() {
        return;
    }
    cx.set_global(Bound);
    cx.bind_keys([KeyBinding::new("shift-enter", Confirm { secondary: false }, Some("Dialog"))]);
}

/// A dialog with [`Choices`] as its buttons – call in the dialog's builder.
pub trait WithChoices: Sized {
    fn choices(self, choices: &Rc<Choices>, window: &mut Window, cx: &mut App) -> Self;
}

impl WithChoices for Dialog {
    fn choices(self, choices: &Rc<Choices>, window: &mut Window, cx: &mut App) -> Self {
        choices.built(window, cx);
        self.footer(choices.footer(window)).on_ok(choices.on_ok())
    }
}

impl WithChoices for AlertDialog {
    fn choices(self, choices: &Rc<Choices>, window: &mut Window, cx: &mut App) -> Self {
        choices.built(window, cx);
        self.footer(choices.footer(window)).on_ok(choices.on_ok())
    }
}

/// A dialog asking for one line of text (see [`ask_text`]).
pub struct TextAsk {
    pub title: SharedString,
    /// What the field holds at first.
    pub initial: String,
    /// Selected at first (the name without its extension, say); `None`: the
    /// cursor at the end.
    pub select: Option<std::ops::Range<usize>>,
    pub placeholder: Option<SharedString>,
    /// A muted line above the field.
    pub note: Option<SharedString>,
    /// Dots instead of the text (a password).
    pub masked: bool,
    /// The main button ("OK", "Rename", "Create" …).
    pub ok: SharedString,
    pub width: f32,
    /// Whether what is typed may be taken; until it is, "OK" and Enter
    /// leave the dialog open.
    pub valid: fn(&str) -> bool,
}

impl TextAsk {
    /// "OK" for any text that is not empty, 420 px wide.
    pub fn new(title: impl Into<SharedString>) -> Self {
        TextAsk {
            title: title.into(),
            initial: String::new(),
            select: None,
            placeholder: None,
            note: None,
            masked: false,
            ok: tr!("OK").into(),
            width: 420.,
            valid: |text| !text.trim().is_empty(),
        }
    }
}

/// A name for one entry (spaces around it go): see
/// [`platzwart_core::rename::valid_name`].
pub fn valid_name(text: &str) -> bool {
    platzwart_core::rename::valid_name(text.trim())
}

/// Asks for a line of text: the field with the focus, "Cancel" and the main
/// button beside it (Enter does it). `on_ok` gets the text as typed, once
/// it is valid; the dialog closes then.
pub fn ask_text(ask: TextAsk, window: &mut Window, cx: &mut App, on_ok: impl Fn(String, &mut Window, &mut App) + 'static) {
    let TextAsk { title, initial, select, placeholder, note, masked, ok, width, valid } = ask;
    let input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).masked(masked).default_value(initial);
        if let Some(placeholder) = placeholder {
            input = input.placeholder(placeholder);
        }
        input
    });
    if let Some(range) = select {
        input.update(cx, |i, cx| i.set_selected_range(range, cx));
    }
    let confirm = {
        let input = input.clone();
        move |window: &mut Window, cx: &mut App| {
            let text = input.read(cx).value().to_string();
            if !valid(&text) {
                return;
            }
            window.close_dialog(cx);
            on_ok(text, window, cx);
        }
    };
    let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::checked(ok, Kind::Plain, confirm)], 1, cx);
    let dialog_input = input.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let muted = cx.theme().muted_foreground;
        dialog
            .title(title.clone())
            .w(px(width))
            .child(
                v_flex()
                    .gap_2()
                    .children(note.clone().map(|note| div().text_xs().text_color(muted).child(note)))
                    .child(Input::new(&dialog_input)),
            )
            .choices(&choices, window, cx)
    });
    window.focus(&input.focus_handle(cx), cx);
}

#[cfg(test)]
mod tests {
    use super::{Choice, Choices, Kind, WithChoices as _};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::input::{Input, InputState};
    use gpui_kit::{
        App, AppContext as _, Bounds, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext,
        VisualTestContext,
        Window, WindowBounds, WindowOptions, div, point, px, size,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// A dialog with a text field, as "Rename": [Cancel] [OK], OK only
    /// with something typed. Returns the field and how often OK went
    /// through.
    fn ask_name(cx: &mut VisualTestContext) -> (Entity<InputState>, Rc<Cell<usize>>) {
        let done = Rc::new(Cell::new(0));
        let count = done.clone();
        let input = cx.update(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let field = input.clone();
            let ok = move |window: &mut Window, cx: &mut App| {
                if field.read(cx).value().is_empty() {
                    return;
                }
                count.set(count.get() + 1);
                window.close_dialog(cx);
            };
            let choices = Choices::beside_input(vec![Choice::cancel("Cancel"), Choice::checked("OK", Kind::Plain, ok)], 1, cx);
            let dialog_input = input.clone();
            window.open_dialog(cx, move |dialog, window, cx| dialog.child(Input::new(&dialog_input)).choices(&choices, window, cx));
            window.focus(&input.focus_handle(cx), cx);
            input
        });
        cx.run_until_parked();
        (input, done)
    }

    fn open(cx: &mut TestAppContext) -> VisualTestContext {
        cx.update(gpui_kit::init);
        let window = cx.update(|cx| {
            let bounds = Bounds { origin: point(px(0.), px(0.)), size: size(px(600.), px(400.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Blank)).expect("test window").0
        });
        VisualTestContext::from_window(window, cx)
    }

    fn dialog_open(cx: &mut VisualTestContext) -> bool {
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    /// Enter in the field does the main action – once; with nothing typed
    /// the dialog stays. The focus stays in the field meanwhile.
    #[gpui_kit::test]
    fn enter_in_a_field_does_the_main_action(cx: &mut TestAppContext) {
        let cx = &mut open(cx);
        let (input, done) = ask_name(cx);
        assert!(cx.update(|window, cx| input.focus_handle(cx).is_focused(window)), "the field keeps the focus");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(dialog_open(cx), "nothing typed: the dialog stays");
        assert_eq!(done.get(), 0);
        cx.simulate_input("neu");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(done.get(), 1, "OK, once");
        assert!(!dialog_open(cx), "and closed");
    }

    /// `ask_text` with `valid_name`: a name with `/` keeps the dialog open,
    /// a good one reaches `on_ok` as typed, and the dialog closes.
    #[gpui_kit::test]
    fn ask_text_takes_only_what_is_valid(cx: &mut TestAppContext) {
        use super::{TextAsk, ask_text, valid_name};
        let cx = &mut open(cx);
        let got = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let log = got.clone();
        cx.update(|window, cx| {
            let ask = TextAsk { initial: "a/b".into(), valid: valid_name, ..TextAsk::new("Name") };
            ask_text(ask, window, cx, move |text, _, _| log.borrow_mut().push(text));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(dialog_open(cx), "a/b is no name: the dialog stays");
        assert!(got.borrow().is_empty());
        // Select all in the field: Cmd+A on a Mac, Ctrl+A elsewhere.
        cx.simulate_keystrokes("secondary-a backspace");
        cx.simulate_input("neu.txt");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(*got.borrow(), ["neu.txt"]);
        assert!(!dialog_open(cx));
    }

    /// Without a text field the main action has the focus from the start –
    /// set when the dialog is first drawn, not the first button.
    #[gpui_kit::test]
    fn the_main_action_starts_marked(cx: &mut TestAppContext) {
        let cx = &mut open(cx);
        let done = Rc::new(Cell::new(false));
        let log = done.clone();
        let choices = cx.update(|window, cx| {
            let choices = Choices::new(vec![Choice::cancel("Cancel"), Choice::new("Accept", Kind::Plain, move |_, _| log.set(true))], 1, cx);
            let buttons = choices.clone();
            window.open_dialog(cx, move |dialog, window, cx| dialog.choices(&buttons, window, cx));
            choices
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|window, _| choices.focused(window)), Some(1));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(done.get() && !dialog_open(cx));
    }

    /// Shift+Enter is Enter: in a one-line field the main action. In a
    /// text area it stays a line break, and the dialog stays open.
    #[gpui_kit::test]
    fn shift_enter_is_enter_but_breaks_lines_in_a_text_area(cx: &mut TestAppContext) {
        use gpui_kit::component::input::{Textarea, TextareaState};
        let cx = &mut open(cx);
        let (_, done) = ask_name(cx);
        cx.simulate_input("neu");
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        assert_eq!(done.get(), 1, "in the field: the main action");
        assert!(!dialog_open(cx), "and closed");

        let done = Rc::new(Cell::new(0));
        let count = done.clone();
        let area = cx.update(|window, cx| {
            let area = cx.new(|cx| TextareaState::new(window, cx));
            let ok = Choice::new("OK", Kind::Plain, move |_, _| count.set(count.get() + 1));
            let choices = Choices::beside_input(vec![Choice::cancel("Cancel"), ok], 1, cx);
            let field = area.clone();
            window.open_dialog(cx, move |dialog, window, cx| dialog.child(Textarea::new(&field)).choices(&choices, window, cx));
            window.focus(&area.focus_handle(cx), cx);
            area
        });
        cx.run_until_parked();
        cx.simulate_input("a");
        cx.simulate_keystrokes("shift-enter");
        cx.simulate_input("b");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| area.read(cx).value().to_string()), "a\nb", "a line break");
        assert!(dialog_open(cx), "the dialog stays");
        assert_eq!(done.get(), 0, "OK not done");
    }

    /// From the field Tab goes to the buttons; the one it reaches is what
    /// Enter does then – here "Cancel".
    #[gpui_kit::test]
    fn tab_leaves_the_field_for_the_buttons(cx: &mut TestAppContext) {
        let cx = &mut open(cx);
        let (_, done) = ask_name(cx);
        cx.simulate_input("neu");
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(done.get(), 0, "Cancel: nothing done");
        assert!(!dialog_open(cx), "closed");
    }
}
