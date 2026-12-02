//! Separator lines between the rows of the file table and the folder tree.
//! Off by default; switched in "Ansicht" or the settings, remembered.

use gpui_kit::component::{ActiveTheme as _, Theme};
use gpui_kit::{App, Global, Hsla, transparent_black};
use platzwart_core::browse;

struct Lines {
    on: bool,
    /// The theme's row border colour, put back when the lines are shown.
    color: Hsla,
}

impl Global for Lines {}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<Lines>().is_some_and(|lines| lines.on)
}

/// Shows or hides the lines and remembers the choice.
pub fn set(on: bool, cx: &mut App) {
    apply(on, cx);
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
    apply(on, cx);
}

/// After a theme change: the new theme's row colour, the lines as before.
pub fn reapply(cx: &mut App) {
    let on = enabled(cx);
    let color = cx.theme().table_row_border;
    cx.set_global(Lines { on, color });
    Theme::global_mut(cx).table_row_border = if on { color } else { transparent_black() };
}

fn apply(on: bool, cx: &mut App) {
    let color = match cx.try_global::<Lines>() {
        Some(lines) => lines.color,
        None => cx.theme().table_row_border,
    };
    cx.set_global(Lines { on, color });
    // The file table draws its row borders in this colour.
    Theme::global_mut(cx).table_row_border = if on { color } else { transparent_black() };
}

fn file() -> Option<std::path::PathBuf> {
    browse::config_dir().map(|d| d.join("trennlinien.txt"))
}

#[cfg(test)]
mod tests {
    use super::{enabled, set};
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::{TestAppContext, transparent_black};

    #[gpui_kit::test]
    fn switching_hides_and_restores_the_row_lines(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let original = cx.theme().table_row_border;
            set(false, cx);
            assert!(!enabled(cx));
            assert_eq!(cx.theme().table_row_border, transparent_black());
            set(true, cx);
            assert!(enabled(cx));
            assert_eq!(cx.theme().table_row_border, original);
        });
    }
}
