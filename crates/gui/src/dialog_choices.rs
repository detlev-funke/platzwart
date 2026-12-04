//! The buttons at a dialog's foot, one of them active: it has the focus,
//! is the only one drawn filled, and is what Enter (or Space) does. At first
//! that is the dialog's main action; ← and → (and Tab) make another one
//! active. A click runs a button directly.
//!
//! Without this the dialog's own Enter does "OK" while the focus ring may
//! sit on "Cancel" – what is marked and what happens would differ.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::actions::Confirm;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{WindowExt as _, h_flex};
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

/// What a button does, after the dialog closed.
type Run = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct Choice {
    pub label: SharedString,
    pub kind: Kind,
    pub tooltip: Option<SharedString>,
    /// What it does after the dialog closed; `None` only closes it.
    pub run: Option<Run>,
    /// Set apart on the left, away from the others (a less usual way out).
    pub apart: bool,
}

impl Choice {
    pub fn new(label: impl Into<SharedString>, kind: Kind, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { label: label.into(), kind, tooltip: None, run: Some(Rc::new(run)), apart: false }
    }

    /// Only closes the dialog.
    pub fn cancel(label: impl Into<SharedString>) -> Self {
        Self { label: label.into(), kind: Kind::Plain, tooltip: None, run: None, apart: false }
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
    /// The dialog has been built once (the focus set then).
    built: Cell<bool>,
}

impl Choices {
    pub fn new(choices: Vec<Choice>, main: usize, cx: &mut App) -> Rc<Self> {
        let focus = choices.iter().map(|_| cx.focus_handle()).collect();
        Rc::new(Self { main: main.min(choices.len().saturating_sub(1)), choices, focus, built: Cell::new(false) })
    }

    /// The main action active – right after the dialog is opened, and again
    /// when it is built the first time. Otherwise the dialog would give the
    /// focus to its first button – perhaps "Delete for good".
    pub fn focus_main(&self, window: &mut Window, cx: &mut App) {
        if let Some(focus) = self.focus.get(self.main) {
            focus.focus(window, cx);
        }
    }

    /// For the dialog's builder: [`Self::focus_main`] the first time.
    pub fn built(&self, window: &mut Window, cx: &mut App) {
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

    /// Closes the dialog and does what button `ix` stands for.
    pub fn run(&self, ix: usize, window: &mut Window, cx: &mut App) {
        window.close_dialog(cx);
        if let Some(run) = self.choices.get(ix).and_then(|c| c.run.clone()) {
            run(window, cx);
        }
    }

    /// The active one one further (`delta` -1: to the left), not past the ends.
    fn step(&self, delta: isize, window: &mut Window, cx: &mut App) {
        let next = (self.active(window) as isize + delta).clamp(0, self.focus.len() as isize - 1) as usize;
        self.focus[next].focus(window, cx);
    }

    /// The row of buttons, for the dialog's footer.
    pub fn footer(self: &Rc<Self>, window: &Window) -> impl IntoElement + use<> {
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
            // Enter: the active button – not the dialog's "OK".
            .on_action(move |_: &Confirm, window, cx| {
                let ix = enter.active(window);
                enter.run(ix, window, cx);
            })
    }
}
