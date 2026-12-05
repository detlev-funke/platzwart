//! Separator lines between the rows of the file table and the folder tree.
//! Off by default; switched in "View" or the settings, remembered. The
//! lines of the table head (between the columns, below the head) always
//! stay.

use gpui_kit::{App, Global};
use platzwart_core::settings;

struct Lines(bool);

impl Global for Lines {}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<Lines>().is_some_and(|lines| lines.0)
}

/// Shows or hides the lines and remembers the choice.
pub fn set(on: bool, cx: &mut App) {
    cx.set_global(Lines(on));
    let _ = settings::write(FILE, if on { "an\n" } else { "aus\n" });
}

/// Applies the remembered choice (at startup).
pub fn restore(cx: &mut App) {
    let on = settings::read(FILE).is_some_and(|t| t.trim() == "an");
    cx.set_global(Lines(on));
}

const FILE: &str = "trennlinien.txt";

#[cfg(test)]
mod tests {
    use super::{enabled, set};
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn switching(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert!(!enabled(cx), "off by default");
            set(true, cx);
            assert!(enabled(cx));
            set(false, cx);
            assert!(!enabled(cx));
        });
    }
}
