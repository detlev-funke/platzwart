//! A double-click on the border after a column's title fits the column to
//! its content, as in Explorer: gpui-component asks the table's delegate
//! (`TableDelegate::fit_column`) how wide the column's cells and title are
//! drawn, and adds the cell padding. Here the texts are measured in the
//! style the table draws them in – for tables with rows of a given height
//! (`Size::Size`), whose cells keep the text style around the table; the
//! named sizes would set a text size of their own in each cell.

use gpui_kit::{AbsoluteLength, FontStyle, Pixels, SharedString, TextStyle, Window, px, rems};

/// Measures texts as a table draws them: in the text style its cells had
/// when last drawn (`remember`, from inside a cell), else the window's.
#[derive(Default)]
pub struct Measure {
    style: Option<TextStyle>,
}

impl Measure {
    /// While a cell is drawn: the text style the table gives its cells.
    pub fn remember(&mut self, window: &Window) {
        self.style = Some(window.text_style());
    }

    fn style(&self, window: &Window) -> TextStyle {
        self.style.clone().unwrap_or_else(|| window.text_style())
    }

    /// The width of `text` drawn in the table's style.
    pub fn text(&self, text: &str, window: &Window) -> Pixels {
        self.styled(text, None, false, window)
    }

    /// The width of `text` drawn in the table's style, in another size
    /// (in rems, as `text_xs` is 0.75) or in italics.
    pub fn styled(&self, text: &str, size: Option<f32>, italic: bool, window: &Window) -> Pixels {
        if text.is_empty() {
            return px(0.);
        }
        let mut style = self.style(window);
        if let Some(size) = size {
            style.font_size = AbsoluteLength::Rems(rems(size));
        }
        if italic {
            style.font_style = FontStyle::Italic;
        }
        let font_size = style.font_size.to_pixels(window.rem_size());
        let run = style.to_run(text.len());
        window.text_system().shape_line(SharedString::from(text.to_string()), font_size, &[run], None).width
    }

    /// `rem` rems in pixels: gaps and icons grow with the zoom.
    pub fn rems(&self, rem: f32, window: &Window) -> Pixels {
        rems(rem).to_pixels(window.rem_size())
    }

    /// What the table puts after a title it sorts by: its arrow, 0.75 rem
    /// with 2 pixels on each side.
    pub fn sort_arrow(&self, window: &Window) -> Pixels {
        self.rems(0.75, window) + px(4.)
    }
}

/// The widest of `widths`; `None` without any.
pub fn widest(widths: impl IntoIterator<Item = Pixels>) -> Option<Pixels> {
    widths.into_iter().reduce(Pixels::max)
}
