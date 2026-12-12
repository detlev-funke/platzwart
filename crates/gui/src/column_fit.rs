//! A double-click on the border after a column's title fits the column to
//! its content, as in Explorer: gpui-component asks the table's delegate
//! (`TableDelegate::fit_column`) how wide the column's cells and title are
//! drawn, and adds the cell padding. Here the texts are measured in the
//! style the table draws them in – for tables with rows of a given height
//! (`Size::Size`), whose cells keep the text style around the table; the
//! named sizes would set a text size of their own in each cell.

use gpui_kit::{AbsoluteLength, FontStyle, Pixels, SharedString, TextStyle, Window, WindowTextSystem, px, rems};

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

    /// The text size the cells were last drawn in (tests).
    #[cfg(test)]
    pub fn text_size(&self, window: &Window) -> Pixels {
        self.style.as_ref().expect("a cell drawn").font_size.to_pixels(window.rem_size())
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
        self.shape(window).styled(window.text_system(), text, size, italic)
    }

    /// The style and the size of a rem, to measure with beside the window.
    pub fn shape(&self, window: &Window) -> Shape {
        Shape { style: self.style(window), rem_size: window.rem_size() }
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

/// How the table's texts are shaped: its style and the size of a rem –
/// taken along to a thread, which shapes with a text system of its own.
#[derive(Clone)]
pub struct Shape {
    style: TextStyle,
    rem_size: Pixels,
}

impl Shape {
    /// `rem` rems in pixels.
    pub fn rems(&self, rem: f32) -> Pixels {
        rems(rem).to_pixels(self.rem_size)
    }

    /// As [`Measure::styled`], shaped by `texts`: the window's, or one of
    /// a thread (`WindowTextSystem::new` with the app's text system).
    pub fn styled(&self, texts: &WindowTextSystem, text: &str, size: Option<f32>, italic: bool) -> Pixels {
        if text.is_empty() {
            return px(0.);
        }
        let mut style = self.style.clone();
        if let Some(size) = size {
            style.font_size = AbsoluteLength::Rems(rems(size));
        }
        if italic {
            style.font_style = FontStyle::Italic;
        }
        let font_size = style.font_size.to_pixels(self.rem_size);
        let run = style.to_run(text.len());
        texts.shape_line(SharedString::from(text.to_string()), font_size, &[run], None).width
    }
}

/// A cell to measure: `fixed` (an icon, gaps) beside its texts.
#[derive(Default)]
pub struct FitCell {
    pub fixed: Pixels,
    pub texts: Vec<FitText>,
}

/// A text of a cell: in `size` rems (else the table's size), italic or
/// not; `add` after it, and with that at least `least` (a badge).
pub struct FitText {
    pub text: String,
    pub size: Option<f32>,
    pub italic: bool,
    pub add: Pixels,
    pub least: Pixels,
}

impl FitCell {
    /// One text, in the table's size.
    pub fn text(text: String, italic: bool) -> Self {
        Self { fixed: px(0.), texts: vec![FitText { text, size: None, italic, add: px(0.), least: px(0.) }] }
    }

    /// How wide it is drawn.
    pub fn width(&self, shape: &Shape, texts: &WindowTextSystem) -> Pixels {
        self.texts.iter().fold(self.fixed, |width, t| width + (shape.styled(texts, &t.text, t.size, t.italic) + t.add).max(t.least))
    }
}

/// The widest of `widths`; `None` without any.
pub fn widest(widths: impl IntoIterator<Item = Pixels>) -> Option<Pixels> {
    widths.into_iter().reduce(Pixels::max)
}
