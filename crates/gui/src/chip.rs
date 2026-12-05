//! One chip as the chip fields draw it (the search field, the search terms,
//! the exclusions): framed in its kind's color while on, muted and struck
//! through when off, its symbol in front, the label, and a × behind it
//! ([`remove_button`]) to remove it. The colors and symbols of the kinds
//! are [`Look`]'s, so a kind looks the same everywhere.
//!
//! The callers add their own clicks: on the chip (switch it on or off), on
//! the × and – in the exclusions – on the symbol (switch the kind).

use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::chip_help::Look;

/// A chip's color and symbol: its kind's ([`Look`]), or one of its own
/// (a search term, a group that is gone).
#[derive(Clone)]
pub struct Paint {
    pub color: Hsla,
    pub icon: IconName,
    /// The symbol stays muted while on too (a search term, which is of no kind).
    pub muted_symbol: bool,
}

impl Paint {
    pub fn new(color: Hsla, icon: IconName) -> Self {
        Self { color, icon, muted_symbol: false }
    }

    /// See [`Paint::muted_symbol`].
    pub fn muted_symbol(self) -> Self {
        Self { muted_symbol: true, ..self }
    }
}

impl From<Look> for Paint {
    fn from(look: Look) -> Self {
        Self::new(look.color(), look.icon())
    }
}

/// A chip without its ×: frame, symbol, label, and a tooltip saying what
/// it is (`what`, if given) and whether it is on.
pub fn chip(id: impl Into<ElementId>, paint: impl Into<Paint>, label: impl Into<SharedString>, on: bool, what: Option<SharedString>, cx: &App) -> Stateful<Div> {
    chip_with_symbol(id, paint, label, on, what, IntoElement::into_any_element, cx)
}

/// [`chip`], its symbol wrapped by `symbol` (to click on it).
pub fn chip_with_symbol(
    id: impl Into<ElementId>,
    paint: impl Into<Paint>,
    label: impl Into<SharedString>,
    on: bool,
    what: Option<SharedString>,
    symbol: impl FnOnce(Icon) -> AnyElement,
    cx: &App,
) -> Stateful<Div> {
    let Paint { color, icon, muted_symbol } = paint.into();
    let muted = cx.theme().muted_foreground;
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
                this.border_color(color.opacity(0.45)).bg(color.opacity(0.12))
            } else {
                this.border_color(muted.opacity(0.3)).text_color(muted).line_through()
            }
        })
        .tooltip(move |window, cx| {
            let state = if on { tr!("On – click to switch off") } else { tr!("Off – click to switch on") };
            let text = match &what {
                Some(what) => format!("{what}\n{state}"),
                None => state.to_string(),
            };
            Tooltip::new(text).build(window, cx)
        })
        .child(symbol(Icon::new(icon).xsmall().text_color(if on && !muted_symbol { color } else { muted })))
        .child(label.into())
}

/// The × behind a chip, in the chip's `color` under the mouse.
pub fn remove_button(id: impl Into<ElementId>, color: Hsla, cx: &App) -> Stateful<Div> {
    div().id(id).px_0p5().text_color(cx.theme().muted_foreground).hover(move |s| s.text_color(color)).child("×")
}
