//! One look for every table: the Files panel, the Changes panel, what an
//! archive holds in the preview, the rename list and the files in the way
//! of an extraction draw their cells in the same text size and their rows
//! in the same height. Both follow the zoom (Ctrl + mouse wheel, see
//! `zoom`), so zooming makes them all larger or smaller alike.

use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::component::table::{DataTable, TableDelegate, TableState};
use gpui_kit::{App, Div, Entity, ParentElement as _, Pixels, Styled as _, div};

/// Height of a row (and of the column titles) at 100 % zoom.
const ROW_HEIGHT: f32 = 32.0;

/// A row's height at the current zoom.
pub fn row_height(cx: &App) -> Pixels {
    crate::zoom::scaled(ROW_HEIGHT, cx)
}

/// The table of `state` as every table is drawn: the text size around it,
/// the height of its rows. The caller gives it its room (`size_full`,
/// `flex_1` …).
pub fn table<D: TableDelegate>(state: &Entity<TableState<D>>, cx: &App) -> Div {
    div().text_sm().child(DataTable::new(state).with_size(Size::Size(row_height(cx))))
}

/// Checks a table drawn: its cells' text size (`text`, from the table's
/// `column_fit::Measure`) and the distance from one row to the next
/// (`pitch`) are those of every table at the current zoom.
#[cfg(test)]
pub fn assert_drawn_alike(what: &str, text: Pixels, pitch: Pixels, window: &gpui_kit::Window, cx: &App) {
    let expected_text = gpui_kit::rems(0.875).to_pixels(window.rem_size());
    assert_eq!(text, expected_text, "{what}: the text size of every table");
    assert_eq!(pitch, row_height(cx), "{what}: the row height of every table");
}
