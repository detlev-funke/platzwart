//! Separator lines between the rows of the file table and the folder tree.
//! Off by default; switched in "View" or the settings, remembered. The
//! lines of the table head (between the columns, below the head) always
//! stay.

use gpui_kit::{App, Global};
use platzwart_core::browse;

struct Lines(bool);

impl Global for Lines {}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<Lines>().is_some_and(|lines| lines.0)
}

/// Shows or hides the lines and remembers the choice.
pub fn set(on: bool, cx: &mut App) {
    cx.set_global(Lines(on));
    // Tests must not touch the real settings.
    if let Some(file) = file().filter(|_| !cfg!(test)) {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, if on { "an\n" } else { "aus\n" });
    }
}

/// Applies the remembered choice (at startup).
pub fn restore(cx: &mut App) {
    let on = file().and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|t| t.trim() == "an");
    cx.set_global(Lines(on));
}

fn file() -> Option<std::path::PathBuf> {
    browse::config_dir().map(|d| d.join("trennlinien.txt"))
}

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
