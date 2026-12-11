//! The preview's hex view: a file's bytes, 16 a row – the offset, the
//! bytes in hex (two groups of eight), the same as characters (`·` for
//! what is no printable ASCII). Only what is shown is read, in blocks of
//! 64 KiB on a background thread, so the size of the file does not matter.
//! The rows are counted in `u64` and scrolled by the view itself: gpui's
//! pixels (`f32`) lose their precision long before the end of a large file.
//!
//! A click selects a byte, Shift+click or dragging a range; the arrow keys,
//! Page Up/Down, Home/End (with Ctrl: the file's start and end) move, with
//! Shift they select. Ctrl+C copies the bytes selected as hex, Ctrl+A
//! selects all, Ctrl+G goes to the field for an offset.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::*;

use platzwart_core::format;

/// Bytes a row.
pub const WIDTH: u64 = 16;
/// Read in blocks of this size.
const BLOCK: u64 = 64 * 1024;
/// Blocks kept beyond those shown.
const BLOCKS_KEPT: usize = 32;
/// Copied at most (as hex: three characters a byte).
const MAX_COPY: u64 = 4 * 1024 * 1024;
const FONT_SIZE: f32 = 13.0;
/// Space around the rows.
const PAD: f32 = 8.0;
/// Width of the bar beside the rows that scrolls through the whole file.
pub const TRACK: f32 = 14.0;

/// Where a row's parts are, in characters of the monospace font: the
/// offset (`digits` wide), two spaces, the bytes in hex (`XX `, one more
/// space after the eighth), a space, the characters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub digits: usize,
}

impl Layout {
    /// Offsets with 8 hex digits, more for files beyond 4 GiB.
    pub fn for_len(len: u64) -> Self {
        let last = len.saturating_sub(1);
        let digits = (64 - last.leading_zeros() as usize).div_ceil(4);
        Self { digits: digits.max(8) }
    }

    fn hex_start(self) -> usize {
        self.digits + 2
    }

    /// The column of byte `i`'s hex.
    #[cfg(test)]
    pub fn hex_col(self, i: usize) -> usize {
        self.hex_start() + 3 * i + usize::from(i >= 8)
    }

    /// The column of byte `i`'s character.
    pub fn char_col(self, i: usize) -> usize {
        self.hex_start() + 50 + i
    }

    /// The byte of a row at column `col` (a click): on its hex or its
    /// character; left of them the first, right of them the last.
    pub fn byte_at(self, col: usize) -> usize {
        let hex = self.hex_start();
        if col >= self.char_col(0) {
            (col - self.char_col(0)).min(15)
        } else if col >= hex + 49 {
            15
        } else if col >= hex {
            let c = col - hex;
            if c < 25 { (c / 3).min(7) } else { 8 + ((c - 25) / 3).min(7) }
        } else {
            0
        }
    }
}

/// What a part of a row is, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Offset,
    Byte,
    /// A zero byte (dimmed: often padding).
    Zero,
    /// A character, or `·` for one that is not printable ASCII.
    Char,
    NoChar,
    /// Not read yet.
    Missing,
    Space,
}

/// A row as text, with what each part of it is and where bytes `selected`
/// (of the row: 0 to 15) are. `bytes` are those of the row, `None` where
/// not read yet.
pub fn row_text(offset: u64, bytes: &[Option<u8>], layout: Layout, selected: Range<usize>) -> (String, Vec<(Range<usize>, Part, bool)>) {
    let mut text = String::with_capacity(layout.char_col(16));
    let mut parts: Vec<(Range<usize>, Part, bool)> = Vec::new();
    let mut push = |text: &mut String, s: &str, part: Part, on: bool| {
        let start = text.len();
        text.push_str(s);
        match parts.last_mut() {
            Some((range, last, last_on)) if *last == part && *last_on == on && range.end == start => range.end = text.len(),
            _ => parts.push((start..text.len(), part, on)),
        }
    };
    push(&mut text, &format!("{offset:0width$X}", width = layout.digits), Part::Offset, false);
    push(&mut text, "  ", Part::Space, false);
    for i in 0..16 {
        let on = selected.contains(&i);
        match bytes.get(i) {
            Some(Some(0)) => push(&mut text, "00", Part::Zero, on),
            Some(Some(b)) => push(&mut text, &format!("{b:02X}"), Part::Byte, on),
            Some(None) => push(&mut text, "··", Part::Missing, on),
            None => push(&mut text, "  ", Part::Space, false),
        }
        // The space between two selected bytes is selected too.
        let joined = on && selected.contains(&(i + 1)) && i + 1 < bytes.len();
        push(&mut text, if i == 7 { "  " } else { " " }, Part::Space, joined);
    }
    push(&mut text, " ", Part::Space, false);
    for (i, byte) in bytes.iter().enumerate().take(16) {
        let on = selected.contains(&i);
        match byte {
            Some(b @ 0x20..=0x7e) => push(&mut text, &char::from(*b).to_string(), Part::Char, on),
            Some(_) => push(&mut text, "·", Part::NoChar, on),
            None => push(&mut text, " ", Part::Missing, on),
        }
    }
    (text, parts)
}

/// An offset typed: hex (as shown), with or without `0x` or a trailing `h`.
pub fn parse_offset(text: &str) -> Option<u64> {
    let text = text.trim().replace([' ', '_'], "");
    let text = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(&text);
    let text = text.strip_suffix(['h', 'H']).unwrap_or(text);
    if text.is_empty() {
        return None;
    }
    u64::from_str_radix(text, 16).ok()
}

/// Up to `len` bytes of the file from `offset` (fewer at its end).
pub fn read_at(path: &Path, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity(len);
    file.take(len as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Font and measures of the rows (of the line view's too).
pub struct Metrics {
    pub font: Font,
    pub font_size: Pixels,
    pub cell: Pixels,
    pub line: Pixels,
}

pub fn metrics(window: &mut Window, cx: &App) -> Metrics {
    let font = font(cx.theme().mono_font_family.clone());
    let font_size = crate::zoom::scaled(FONT_SIZE, cx);
    let text = window.text_system();
    let id = text.resolve_font(&font);
    let cell = text.advance(id, font_size, 'm').map(|s| s.width).unwrap_or(font_size * 0.6);
    Metrics { font, font_size, cell, line: (font_size * 1.45).round() }
}

pub struct HexView {
    path: PathBuf,
    len: u64,
    layout: Layout,
    focus: FocusHandle,
    /// The first row shown.
    first: u64,
    /// Rows that fit, as measured last.
    fit: usize,
    /// Scrolling by less than a row adds up.
    scrolled: f32,
    blocks: HashMap<u64, Arc<[u8]>>,
    /// The blocks read, the one used last at the back.
    kept: VecDeque<u64>,
    reading: HashSet<u64>,
    error: Option<String>,
    /// Where the selection began and where it ends (the byte moved by the keys).
    anchor: u64,
    cursor: u64,
    /// The left button went down on the rows / on the bar beside them.
    selecting: bool,
    dragging: bool,
    /// Where the rows and the bar were drawn last (window coordinates).
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    track: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The field for an offset to go to.
    goto: Entity<InputState>,
    goto_failed: Option<String>,
    copying: Option<Task<()>>,
    _goto: Subscription,
}

impl HexView {
    pub fn new(path: PathBuf, len: u64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let goto = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Go to offset (hex)")));
        let subscription = cx.subscribe_in(&goto, window, |this, input, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                let text = input.read(cx).value().to_string();
                this.go_to(&text, cx);
                if this.goto_failed.is_none() {
                    this.focus.focus(window, cx);
                }
            }
        });
        Self {
            path,
            len,
            layout: Layout::for_len(len),
            focus: cx.focus_handle(),
            first: 0,
            fit: 0,
            scrolled: 0.,
            blocks: HashMap::new(),
            kept: VecDeque::new(),
            reading: HashSet::new(),
            error: None,
            anchor: 0,
            cursor: 0,
            selecting: false,
            dragging: false,
            area: Rc::new(Cell::new(None)),
            track: Rc::new(Cell::new(None)),
            goto,
            goto_failed: None,
            copying: None,
            _goto: subscription,
        }
    }

    /// The field for an offset (drawn in the preview's bar).
    pub fn goto_field(&self) -> &Entity<InputState> {
        &self.goto
    }

    /// Whether a field of the view has the keyboard (its keys are its own).
    pub fn typing(&self, window: &Window, cx: &App) -> bool {
        self.goto.read(cx).focus_handle(cx).is_focused(window)
    }

    #[cfg(test)]
    pub fn first_row(&self) -> u64 {
        self.first
    }

    /// The bytes selected, first to last.
    pub fn selection(&self) -> Range<u64> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor) + 1
    }

    fn rows(&self) -> u64 {
        self.len.div_ceil(WIDTH).max(1)
    }

    fn max_first(&self) -> u64 {
        self.rows().saturating_sub(self.fit.max(1) as u64)
    }

    pub fn scroll_to(&mut self, row: u64, cx: &mut Context<Self>) {
        let row = row.min(self.max_first());
        if row != self.first {
            self.first = row;
            cx.notify();
        }
    }

    fn scroll_by(&mut self, rows: i64, cx: &mut Context<Self>) {
        let row = if rows < 0 { self.first.saturating_sub(rows.unsigned_abs()) } else { self.first.saturating_add(rows as u64) };
        self.scroll_to(row, cx);
    }

    /// Scrolls so that the byte at `offset` is shown (in the middle, if
    /// it was far away).
    fn reveal(&mut self, offset: u64, cx: &mut Context<Self>) {
        let row = offset / WIDTH;
        let fit = self.fit.max(1) as u64;
        if row < self.first {
            self.scroll_to(if self.first - row > fit { row.saturating_sub(fit / 2) } else { row }, cx);
        } else if row >= self.first + fit {
            self.scroll_to(if row - (self.first + fit) > fit { row.saturating_sub(fit / 2) } else { row + 1 - fit }, cx);
        }
    }

    /// Moves the end of the selection to `offset` (with `extend` the
    /// selection grows, else it is that byte alone).
    fn select(&mut self, offset: u64, extend: bool, cx: &mut Context<Self>) {
        let offset = offset.min(self.len.saturating_sub(1));
        self.cursor = offset;
        if !extend {
            self.anchor = offset;
        }
        self.reveal(offset, cx);
        cx.notify();
    }

    /// Goes to the offset typed: selects that byte and shows it.
    pub fn go_to(&mut self, text: &str, cx: &mut Context<Self>) {
        match parse_offset(text) {
            Some(offset) => {
                self.goto_failed = None;
                self.select(offset, false, cx);
            }
            None => self.goto_failed = Some(text.trim().to_string()),
        }
        cx.notify();
    }

    /// The bytes of `range` that were read; `None` for those not (yet),
    /// which are asked for.
    fn bytes(&mut self, range: Range<u64>, cx: &mut Context<Self>) -> Vec<Option<u8>> {
        let mut out = Vec::with_capacity((range.end - range.start) as usize);
        for offset in range {
            let block = offset / BLOCK;
            match self.blocks.get(&block) {
                Some(bytes) => out.push(bytes.get((offset % BLOCK) as usize).copied()),
                None => {
                    self.request(block, cx);
                    out.push(None);
                }
            }
        }
        out
    }

    /// Reads a block on a background thread.
    fn request(&mut self, block: u64, cx: &mut Context<Self>) {
        if self.blocks.contains_key(&block) || !self.reading.insert(block) {
            return;
        }
        let path = self.path.clone();
        cx.spawn(async move |this, cx| {
            let read = cx.background_executor().spawn(async move { read_at(&path, block * BLOCK, BLOCK as usize) }).await;
            this.update(cx, |this, cx| {
                this.reading.remove(&block);
                match read {
                    Ok(bytes) => {
                        this.blocks.insert(block, bytes.into());
                        this.kept.push_back(block);
                        this.forget_blocks();
                    }
                    Err(err) => this.error = Some(tr!("Could not read the file: {error}", error = err)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Forgets the blocks used longest ago, but those shown.
    fn forget_blocks(&mut self) {
        let shown = (self.first * WIDTH / BLOCK)..=((self.first + self.fit as u64 + 1) * WIDTH / BLOCK);
        while self.kept.len() > BLOCKS_KEPT + 2 {
            let Some(ix) = self.kept.iter().position(|b| !shown.contains(b)) else { break };
            if let Some(block) = self.kept.remove(ix) {
                self.blocks.remove(&block);
            }
        }
    }

    /// How many blocks are kept (tests: what is read stays small).
    #[cfg(test)]
    pub fn blocks_kept(&self) -> usize {
        self.blocks.len()
    }

    /// Copies the bytes selected as hex (`48 65 6C …`), read on a thread.
    fn copy(&mut self, cx: &mut Context<Self>) {
        let range = self.selection();
        let count = range.end.saturating_sub(range.start).min(self.len.saturating_sub(range.start));
        if count == 0 {
            return;
        }
        if count > MAX_COPY {
            self.error = Some(tr!("Too much to copy: at most {size}.", size = format::bytes(MAX_COPY)));
            return cx.notify();
        }
        let path = self.path.clone();
        self.copying = Some(cx.spawn(async move |this, cx| {
            let read = cx.background_executor().spawn(async move { read_at(&path, range.start, count as usize).map(|b| hex_string(&b)) }).await;
            this.update(cx, |this, cx| {
                match read {
                    Ok(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                    Err(err) => this.error = Some(tr!("Could not read the file: {error}", error = err)),
                }
                this.copying = None;
                cx.notify();
            })
            .ok();
        }));
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let ctrl = k.modifiers.control || k.modifiers.platform;
        let shift = k.modifiers.shift;
        let page = (self.fit.max(1) as u64) * WIDTH;
        let last = self.len.saturating_sub(1);
        let at = self.cursor;
        let to = match k.key.as_str() {
            "c" if ctrl => {
                self.copy(cx);
                return cx.stop_propagation();
            }
            "a" if ctrl => {
                self.anchor = 0;
                self.cursor = last;
                cx.notify();
                return cx.stop_propagation();
            }
            "g" if ctrl => {
                let field = self.goto.read(cx).focus_handle(cx);
                window.focus(&field, cx);
                return cx.stop_propagation();
            }
            "left" => at.saturating_sub(1),
            "right" => (at + 1).min(last),
            "up" => at.saturating_sub(WIDTH),
            "down" => at.saturating_add(WIDTH).min(last),
            "pageup" => at.saturating_sub(page),
            "pagedown" => at.saturating_add(page).min(last),
            "home" if ctrl => 0,
            "end" if ctrl => last,
            "home" => at - at % WIDTH,
            "end" => (at - at % WIDTH + WIDTH - 1).min(last),
            _ => return,
        };
        self.select(to, shift, cx);
        cx.stop_propagation();
    }

    /// The byte under the pointer (in the rows).
    fn byte_at(&self, position: Point<Pixels>, m: &Metrics) -> Option<u64> {
        let area = self.area.get()?;
        let y = f32::from(position.y - area.origin.y - px(PAD)) / f32::from(m.line);
        let row = if y < 0. { self.first.saturating_sub(1) } else { self.first + y as u64 };
        let x = f32::from(position.x - area.origin.x - px(PAD)) / f32::from(m.cell);
        let col = if x < 0. { 0 } else { x as usize };
        let offset = row.saturating_mul(WIDTH).saturating_add(self.layout.byte_at(col) as u64);
        Some(offset.min(self.len.saturating_sub(1)))
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let m = metrics(window, cx);
        if let Some(offset) = self.byte_at(event.position, &m) {
            self.selecting = true;
            self.select(offset, event.modifiers.shift, cx);
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            self.dragging = false;
            return;
        }
        if self.dragging {
            self.track_to(event.position, cx);
        } else if self.selecting {
            let m = metrics(window, cx);
            if let Some(offset) = self.byte_at(event.position, &m) {
                self.select(offset, true, cx);
            }
        }
    }

    /// The bar beside the rows clicked or dragged at `position`: the part
    /// of the file there is shown in the middle.
    fn track_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(track) = self.track.get() else { return };
        let height = f32::from(track.size.height).max(1.);
        let at = (f32::from(position.y - track.origin.y) / height).clamp(0., 1.) as f64;
        let row = (at * self.rows() as f64) as u64;
        self.scroll_to(row.saturating_sub(self.fit as u64 / 2), cx);
    }

    fn scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = metrics(window, cx);
        self.scrolled += f32::from(event.delta.pixel_delta(m.line).y) / f32::from(m.line);
        let rows = self.scrolled.trunc();
        if rows != 0. {
            self.scrolled -= rows;
            self.scroll_by(-(rows as i64), cx);
        }
        cx.stop_propagation();
    }

    /// What the line below the rows says: the byte selected (offset and
    /// value) or the range, the file's size – or what went wrong.
    pub fn status(&self) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        if let Some(text) = &self.goto_failed {
            return tr!("Not an offset: {text}", text = text);
        }
        if self.len == 0 {
            return trn!(0, "{n} byte", "{n} bytes");
        }
        let range = self.selection();
        let count = range.end - range.start;
        let at = if count == 1 {
            let value = self.blocks.get(&(range.start / BLOCK)).and_then(|b| b.get((range.start % BLOCK) as usize)).copied();
            let value = value.map_or_else(String::new, |b| format!(" · {} 0x{b:02X} = {b}", tr!("Byte")));
            format!("{} 0x{:X} ({}){value}", tr!("Offset"), range.start, format::count(range.start))
        } else {
            format!("0x{:X}–0x{:X} · {}", range.start, range.end - 1, trn!(count, "{n} byte selected", "{n} bytes selected"))
        };
        format!("{at} · {}", trn!(self.len, "{n} byte", "{n} bytes"))
    }
}

/// Bytes as hex, a space between them.
fn hex_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (ix, b) in bytes.iter().enumerate() {
        if ix > 0 {
            out.push(' ');
        }
        out.push_str(&format!("{b:02X}"));
    }
    out
}

impl Focusable for HexView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for HexView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let m = metrics(window, cx);
        if let Some(area) = self.area.get() {
            let height = f32::from(area.size.height) - 2. * PAD;
            self.fit = (height / f32::from(m.line)).floor().max(1.) as usize;
        }
        // The window grew, or the file was scrolled to its end before.
        self.first = self.first.min(self.max_first());
        let theme = cx.theme().clone();
        let selection = self.selection();
        let shown = self.fit as u64 + 1;
        let mut rows: Vec<AnyElement> = Vec::new();
        for row in self.first..(self.first + shown).min(self.rows()) {
            let start = row * WIDTH;
            let end = (start + WIDTH).min(self.len);
            let bytes = self.bytes(start..end, cx);
            let selected = if selection.end <= start || selection.start >= end {
                0..0
            } else {
                (selection.start.max(start) - start) as usize..(selection.end.min(end) - start) as usize
            };
            let (text, parts) = row_text(start, &bytes, self.layout, selected);
            let runs: Vec<TextRun> = parts
                .into_iter()
                .map(|(range, part, on)| TextRun {
                    len: range.len(),
                    font: m.font.clone(),
                    color: match part {
                        Part::Offset | Part::Zero | Part::NoChar | Part::Missing => theme.muted_foreground,
                        Part::Byte | Part::Char | Part::Space => theme.foreground,
                    },
                    background_color: on.then_some(theme.selection),
                    underline: None,
                    strikethrough: None,
                })
                .collect();
            rows.push(div().h(m.line).whitespace_nowrap().child(StyledText::new(text).with_runs(runs)).into_any_element());
        }
        self.forget_blocks();

        let area = self.area.clone();
        let rows_view = div()
            .id("hex-rows")
            .debug_selector(|| "hex-rows".into())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .p(px(PAD))
            .font(m.font.clone())
            .text_size(m.font_size)
            .line_height(m.line)
            .text_color(theme.foreground)
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| this.mouse_down(event, window, cx)))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| this.scroll(event, window, cx)))
            .children(rows)
            .child(
                canvas(
                    move |bounds, window, _| {
                        if area.get() != Some(bounds) {
                            area.set(Some(bounds));
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );

        // The bar: where the rows shown are in the whole file.
        let total = self.rows() as f64;
        let thumb_top = (self.first as f64 / total) as f32;
        let thumb_height = ((self.fit as f64 / total) as f32).min(1.);
        let track = self.track.clone();
        let track_view = div()
            .id("hex-track")
            .debug_selector(|| "hex-track".into())
            .relative()
            .flex_shrink_0()
            .w(px(TRACK))
            .h_full()
            .bg(theme.muted.opacity(0.5))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.dragging = true;
                    this.track_to(event.position, cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(2.))
                    .right(px(2.))
                    .top(relative(thumb_top))
                    .h(relative(thumb_height))
                    .min_h(px(8.))
                    .rounded_sm()
                    .bg(theme.muted_foreground.opacity(0.6)),
            )
            .child(
                canvas(move |bounds, _, _| track.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full(),
            );

        v_flex()
            .id("hex-view")
            .key_context("HexView")
            .track_focus(&self.focus)
            .size_full()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key(event, window, cx)))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| this.mouse_move(event, window, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.selecting = false;
                    this.dragging = false;
                }),
            )
            .child(h_flex().flex_1().min_h_0().child(rows_view).child(track_view))
            .child(
                div()
                    .id("hex-status")
                    .debug_selector(|| "hex-status".into())
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(if self.error.is_some() || self.goto_failed.is_some() { theme.danger } else { theme.muted_foreground })
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(self.status()),
            )
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's `test` would come along and stand in for the standard one.
    use super::{Layout, Part, hex_string, parse_offset, row_text};

    /// Offsets with 8 digits up to 4 GiB, then more; bytes found by their
    /// column on both sides.
    #[test]
    fn columns() {
        assert_eq!(Layout::for_len(0).digits, 8);
        assert_eq!(Layout::for_len(1 << 32).digits, 8);
        assert_eq!(Layout::for_len((1 << 32) + 1).digits, 9);
        assert_eq!(Layout::for_len(u64::MAX).digits, 16);
        let l = Layout { digits: 8 };
        assert_eq!((l.hex_col(0), l.hex_col(7), l.hex_col(8), l.hex_col(15), l.char_col(0)), (10, 31, 35, 56, 60));
        for i in 0..16 {
            assert_eq!(l.byte_at(l.hex_col(i)), i);
            assert_eq!(l.byte_at(l.hex_col(i) + 1), i);
            assert_eq!(l.byte_at(l.char_col(i)), i);
        }
        assert_eq!((l.byte_at(0), l.byte_at(200)), (0, 15));
        let (text, _) = row_text(0, &[Some(0); 16], l, 0..0);
        assert_eq!(text.chars().count(), l.char_col(16));
        assert_eq!(text.chars().nth(l.char_col(0)), Some('·'));
    }

    /// A row: offset, hex in two groups, characters; zero bytes dimmed,
    /// what is not printable a dot; the bytes selected marked on both sides.
    #[test]
    fn a_row() {
        let bytes: Vec<Option<u8>> = b"Hallo\0\x01 Welt!\xff\x7f~".iter().map(|&b| Some(b)).collect();
        let (text, parts) = row_text(0x1F0, &bytes, Layout { digits: 8 }, 1..3);
        assert_eq!(text, "000001F0  48 61 6C 6C 6F 00 01 20  57 65 6C 74 21 FF 7F 7E  Hallo·· Welt!··~");
        let at = |s: &str| text.find(s).unwrap();
        let part = |ix: usize| parts.iter().find(|(r, ..)| r.contains(&ix)).map(|(_, p, on)| (*p, *on)).unwrap();
        assert_eq!(part(0), (Part::Offset, false));
        assert_eq!(part(at("00 01")), (Part::Zero, false));
        assert_eq!(part(at("61")), (Part::Byte, true));
        assert_eq!(part(at("61") + 2), (Part::Space, true), "the space between two selected bytes");
        assert_eq!(part(at("6C")), (Part::Byte, true));
        assert_eq!(part(at("6C") + 2), (Part::Space, false), "after the last one not");
        assert_eq!(part(at("Hallo") + 1), (Part::Char, true));
        assert_eq!(part(at("··")), (Part::NoChar, false));
        // The last row of a file: shorter; bytes not read yet as dots.
        let (text, _) = row_text(0, &[Some(b'A'), None], Layout { digits: 8 }, 0..0);
        assert!(text.starts_with("00000000  41 ··    "), "{text:?}");
        assert!(text.ends_with(" A "), "{text:?}");
    }

    #[test]
    fn offsets_typed() {
        assert_eq!(parse_offset("1F00"), Some(0x1F00));
        assert_eq!(parse_offset(" 0x1f00 "), Some(0x1F00));
        assert_eq!(parse_offset("1F00h"), Some(0x1F00));
        assert_eq!(parse_offset("1 0000"), Some(0x10000));
        assert_eq!(parse_offset(""), None);
        assert_eq!(parse_offset("xyz"), None);
        assert_eq!(hex_string(&[0x48, 0x00, 0xFF]), "48 00 FF");
    }
}
