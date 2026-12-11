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
//!
//! Beside the rows a map of the whole file scrolls through it: on the left
//! each block's entropy (light: one value over and over, dark: compressed
//! or encrypted; reversed in a dark theme), on the right the kind of byte
//! most of the block is made of (zero bytes dark grey, FF light grey, text
//! green, control characters blue, bytes 80–FE orange). The pointer on it
//! tells the block's figures in the line below. It is worked out on a
//! thread: the start of each block first, then the blocks whole – on a
//! network drive the samples only. Maps read lately are kept, by file,
//! size and time changed.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::*;

use platzwart_core::byte_map::{ByteMap, Class, Mapper, Stage};
use platzwart_core::text::Stamp;
use platzwart_core::{browse, format};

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
/// Width of the map beside the hex rows (it scrolls through the file too).
pub const MAP: f32 = 22.0;
/// The map's lanes: entropy, then the kind of byte (with a gap).
const ENTROPY_LANE: Range<f32> = 2.0..13.0;
const CLASS_LANE: Range<f32> = 15.0..20.0;
/// The map is worked out in steps of about this long (on a thread).
const MAP_STEP: Duration = Duration::from_millis(30);
/// Maps read lately, kept.
const MAPS_KEPT: usize = 8;

/// Maps read lately (whole, or of a file on the network the samples), by
/// file and when it was changed: shown again at once.
static MAPS: Mutex<Vec<(PathBuf, Stamp, Arc<ByteMap>)>> = Mutex::new(Vec::new());

fn cached_map(path: &Path, stamp: Stamp) -> Option<Arc<ByteMap>> {
    let maps = MAPS.lock().unwrap_or_else(|e| e.into_inner());
    maps.iter().find(|(p, s, _)| p == path && *s == stamp).map(|(_, _, map)| map.clone())
}

fn keep_map(path: PathBuf, stamp: Stamp, map: Arc<ByteMap>) {
    let mut maps = MAPS.lock().unwrap_or_else(|e| e.into_inner());
    maps.retain(|(p, ..)| *p != path);
    maps.push((path, stamp, map));
    if maps.len() > MAPS_KEPT {
        maps.remove(0);
    }
}

/// Entropy's ramp, light to dark (one hue).
const RAMP: [u32; 13] = [
    0xcce3fd, 0xb6d5f8, 0x9dc8f7, 0x84b9f3, 0x6aabf1, 0x519ced, 0x338ced, 0x257de0, 0x2370cd, 0x1b64be, 0x1757ac, 0x0f4a96, 0x0e3d7e,
];

/// The colour of `entropy` (0 to 8 bits): light to dark, in a dark theme
/// the other way round (little entropy fades into the background).
pub fn entropy_color(entropy: f32, dark: bool) -> Hsla {
    let t = (entropy / 8.0).clamp(0.0, 1.0);
    let t = if dark { 1.0 - t } else { t };
    let at = t * (RAMP.len() - 1) as f32;
    let ix = (at.floor() as usize).min(RAMP.len() - 2);
    let frac = at - ix as f32;
    let (a, b) = (rgb(RAMP[ix]), rgb(RAMP[ix + 1]));
    let mix = |x: f32, y: f32| x + (y - x) * frac;
    Rgba { r: mix(a.r, b.r), g: mix(a.g, b.g), b: mix(a.b, b.b), a: 1.0 }.into()
}

/// The colour of a kind of byte; none for blocks of no one kind.
pub fn class_color(class: Class, dark: bool) -> Option<Hsla> {
    let hex = match (class, dark) {
        (Class::Mixed, _) => return None,
        (Class::Zero, false) => 0x4d4d4d,
        (Class::Zero, true) => 0x6b6b6b,
        (Class::Ones, false) => 0xb8b8b8,
        (Class::Ones, true) => 0xd6d6d6,
        (Class::Text, false) => 0x00b894,
        (Class::Text, true) => 0x00a888,
        (Class::Control, false) => 0x257de0,
        (Class::Control, true) => 0x338ced,
        (Class::High, false) => 0xf47230,
        (Class::High, true) => 0xe76624,
    };
    Some(rgb(hex).into())
}

/// What a block of a kind is made of, in words.
fn class_name(class: Class) -> &'static str {
    match class {
        Class::Zero => tr!("mostly zero bytes"),
        Class::Ones => tr!("mostly FF bytes"),
        Class::Text => tr!("mostly text (ASCII)"),
        Class::Control => tr!("mostly control characters"),
        Class::High => tr!("mostly bytes 80–FE"),
        Class::Mixed => tr!("mixed bytes"),
    }
}

/// What the map shows of the blocks `from..to` (one row of its pixels): the
/// mean entropy (to 1/16 bit, so that rows alike are painted at once) and
/// the kind most of them are; `None` for blocks not looked at yet.
fn map_row(map: &ByteMap, from: usize, to: usize) -> Option<(u16, Class)> {
    let mut sum = 0.0;
    let mut known = 0usize;
    let mut kinds = [0usize; 6];
    for stats in map.blocks[from..to].iter().flatten() {
        sum += stats.entropy;
        known += 1;
        kinds[stats.class as usize] += 1;
    }
    if known == 0 {
        return None;
    }
    let order = [Class::Zero, Class::Ones, Class::Text, Class::Control, Class::High, Class::Mixed];
    let class = order.into_iter().max_by_key(|c| kinds[*c as usize]).unwrap_or(Class::Mixed);
    Some((((sum / known as f32) * 16.0).round() as u16, class))
}

/// Paints the map's lanes into `bounds`, a row of pixels at a time (rows
/// alike at once).
fn paint_map(bounds: Bounds<Pixels>, map: &ByteMap, dark: bool, window: &mut Window) {
    let count = map.blocks.len();
    let rows = f32::from(bounds.size.height).floor() as usize;
    if count == 0 || rows == 0 {
        return;
    }
    let lane = |x: &Range<f32>, from: usize, to: usize| {
        Bounds::from_corners(
            point(bounds.origin.x + px(x.start), bounds.origin.y + px(from as f32)),
            point(bounds.origin.x + px(x.end), bounds.origin.y + px(to as f32)),
        )
    };
    let mut run: Option<(usize, Option<(u16, Class)>)> = None;
    let paint = |from: usize, to: usize, row: Option<(u16, Class)>, window: &mut Window| {
        let Some((entropy, class)) = row else { return };
        window.paint_quad(fill(lane(&ENTROPY_LANE, from, to), entropy_color(f32::from(entropy) / 16.0, dark)));
        if let Some(color) = class_color(class, dark) {
            window.paint_quad(fill(lane(&CLASS_LANE, from, to), color));
        }
    };
    for y in 0..rows {
        let from = (y * count / rows).min(count - 1);
        let to = ((y + 1) * count / rows).clamp(from + 1, count);
        let row = map_row(map, from, to);
        match run {
            Some((_, last)) if last == row => {}
            Some((start, last)) => {
                paint(start, y, last, window);
                run = Some((y, row));
            }
            None => run = Some((y, row)),
        }
    }
    if let Some((start, last)) = run {
        paint(start, rows, last, window);
    }
}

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
    /// The map of the whole file, as far as worked out.
    map: Option<Arc<ByteMap>>,
    map_stage: Stage,
    /// The block of the map under the pointer.
    hover: Option<usize>,
    _map: Task<()>,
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
        let map = Self::work_out_map(path.clone(), cx);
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
            map: None,
            map_stage: Stage::Samples(0),
            hover: None,
            _map: map,
            _goto: subscription,
        }
    }

    /// Works the map of the file out on a thread, a step at a time – or
    /// takes the one kept, if the file is unchanged.
    fn work_out_map(path: PathBuf, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            let opened = background
                .spawn({
                    let path = path.clone();
                    async move {
                        let stamp = Stamp::of(&path).ok();
                        if let Some(map) = stamp.and_then(|stamp| cached_map(&path, stamp)) {
                            return Ok(Err(map));
                        }
                        Mapper::open(&path, !browse::on_network(&path)).map(|mapper| Ok((mapper, stamp)))
                    }
                })
                .await;
            let (mut mapper, stamp) = match opened {
                Ok(Ok(fresh)) => fresh,
                Ok(Err(kept)) => {
                    this.update(cx, |this, cx| {
                        this.map = Some(kept);
                        this.map_stage = Stage::Done;
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                // Reading the rows tells what went wrong.
                Err(_) => {
                    this.update(cx, |this, _| this.map_stage = Stage::Done).ok();
                    return;
                }
            };
            let empty = Arc::new(mapper.map());
            let stage = mapper.stage();
            if this.update(cx, |this, _| (this.map, this.map_stage) = (Some(empty), stage)).is_err() {
                return;
            }
            let mut failed = false;
            while mapper.stage() != Stage::Done && !failed {
                let (back, found) = background
                    .spawn(async move {
                        let found = mapper.step(MAP_STEP);
                        (mapper, found)
                    })
                    .await;
                mapper = back;
                let stage = mapper.stage();
                let shown = this.update(cx, |this, cx| {
                    match found {
                        Ok(found) => {
                            let map = Arc::make_mut(this.map.get_or_insert_default());
                            for (ix, stats) in found {
                                if let Some(block) = map.blocks.get_mut(ix) {
                                    *block = Some(stats);
                                }
                            }
                            this.map_stage = stage;
                        }
                        Err(_) => {
                            failed = true;
                            this.map_stage = Stage::Done;
                        }
                    }
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
            if !failed {
                this.update(cx, |this, _| {
                    if let (Some(map), Some(stamp)) = (&this.map, stamp) {
                        keep_map(path, stamp, map.clone());
                    }
                })
                .ok();
            }
        })
    }

    /// The map as far as worked out (tests).
    #[cfg(test)]
    pub fn byte_map(&self) -> Option<&ByteMap> {
        self.map.as_deref().filter(|_| self.map_stage == Stage::Done)
    }

    /// The pointer over the map at `position`: its block is told below.
    fn hover_map(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some(track), Some(map)) = (self.track.get(), &self.map) else { return };
        let height = f32::from(track.size.height).max(1.);
        let share = f64::from(f32::from(position.y - track.origin.y) / height);
        let hover = map.at(share);
        if hover != self.hover {
            self.hover = hover;
            cx.notify();
        }
    }

    /// What the line below says of block `ix` of the map: where it is, its
    /// entropy and χ², its kind, its most frequent values.
    fn map_status(&self, map: &ByteMap, ix: usize) -> String {
        let range = map.range(ix);
        let mut parts = vec![format!("0x{:X}–0x{:X}", range.start, range.end.saturating_sub(1))];
        match map.blocks.get(ix).copied().flatten() {
            None => parts.push(tr!("not looked at yet").to_string()),
            Some(stats) => {
                parts.push(tr!("Entropy {value} bits/byte", value = format::fixed(f64::from(stats.entropy), 2)));
                let chi = format::count(stats.chi_square.round() as u64);
                parts.push(match stats.random_like() {
                    Some(true) => tr!("χ² {value}, like random", value = chi),
                    _ => tr!("χ² {value}", value = chi),
                });
                parts.push(class_name(stats.class).to_string());
                let top: Vec<String> =
                    stats.top.iter().flatten().map(|(value, share)| format!("{value:02X} ({})", format::percent(f64::from(*share)))).collect();
                parts.push(tr!("most frequent: {values}", values = top.join(", ")));
                if stats.sampled {
                    parts.push(tr!("sample of {size}", size = format::bytes(stats.bytes)));
                }
            }
        }
        parts.join(" · ")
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
        if let (Some(ix), Some(map)) = (self.hover, &self.map) {
            return self.map_status(map, ix);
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
        let size = trn!(self.len, "{n} byte", "{n} bytes");
        let count = self.map.as_ref().map_or(0, |map| map.blocks.len()).max(1) as f64;
        match self.map_stage {
            Stage::Samples(done) if self.map.is_some() => {
                format!("{at} · {size} · {}", tr!("Map: samples {percent}", percent = format::percent(done as f64 / count)))
            }
            Stage::Whole(done) => format!("{at} · {size} · {}", tr!("Map: {percent}", percent = format::percent(done as f64 / count))),
            _ => format!("{at} · {size}"),
        }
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

        // The map: the whole file, and where the rows shown are in it.
        let total = self.rows() as f64;
        let thumb_top = (self.first as f64 / total) as f32;
        let thumb_height = ((self.fit as f64 / total) as f32).min(1.);
        let track = self.track.clone();
        let map = self.map.clone();
        let dark = theme.is_dark();
        let track_view = div()
            .id("hex-track")
            .debug_selector(|| "hex-track".into())
            .relative()
            .flex_shrink_0()
            .w(px(MAP))
            .h_full()
            .bg(theme.muted.opacity(0.5))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.dragging = true;
                    this.track_to(event.position, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| this.hover_map(event.position, cx)))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && this.hover.take().is_some() {
                    cx.notify();
                }
            }))
            .child(
                canvas(
                    move |bounds, _, _| track.set(Some(bounds)),
                    move |bounds, _, window, _| {
                        if let Some(map) = map {
                            paint_map(bounds, &map, dark, window);
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(relative(thumb_top))
                    .h(relative(thumb_height))
                    .min_h(px(6.))
                    .border_1()
                    .rounded_sm()
                    .border_color(theme.foreground.opacity(0.7))
                    .bg(theme.foreground.opacity(0.1)),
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
    use super::{Layout, Part, RAMP, class_color, entropy_color, hex_string, map_row, parse_offset, row_text};
    use gpui_kit::{Hsla, rgb};
    use platzwart_core::byte_map::{ByteMap, Class, Histogram};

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

    /// Entropy light to dark (in a dark theme dark to light), one hue; the
    /// kinds of byte their own colours, none for mixed blocks.
    #[test]
    fn colors_of_the_map() {
        let at = |hex: u32| -> Hsla { rgb(hex).into() };
        assert_eq!(entropy_color(0.0, false), at(RAMP[0]));
        assert_eq!(entropy_color(8.0, false), at(RAMP[12]));
        assert_eq!(entropy_color(0.0, true), at(RAMP[12]));
        assert_eq!(entropy_color(8.0, true), at(RAMP[0]));
        let (low, mid, high) = (entropy_color(2.0, false), entropy_color(4.0, false), entropy_color(6.0, false));
        assert!(low.l > mid.l && mid.l > high.l, "darker with more entropy");
        assert_eq!(class_color(Class::Mixed, false), None);
        let kinds = [Class::Zero, Class::Ones, Class::Text, Class::Control, Class::High];
        for dark in [false, true] {
            let colors: Vec<Hsla> = kinds.iter().map(|k| class_color(*k, dark).unwrap()).collect();
            for (i, a) in colors.iter().enumerate() {
                assert!(colors[i + 1..].iter().all(|b| a != b), "each kind its own colour");
            }
        }
    }

    /// A row of the map's pixels: the mean entropy of its blocks (to 1/16
    /// bit) and the kind most of them are; nothing for blocks not looked at.
    #[test]
    fn rows_of_the_map() {
        let stats = |bytes: &[u8]| {
            let mut h = Histogram::default();
            h.add(bytes);
            Some(h.stats(false))
        };
        let mut map = ByteMap::new(4 * 4096);
        map.blocks = vec![stats(&[0; 64]), stats(&[0; 64]), stats(&[0, 1]), None];
        assert_eq!(map_row(&map, 0, 3), Some((5, Class::Zero)), "1 bit in 3 blocks");
        assert_eq!(map_row(&map, 2, 4), Some((16, Class::Mixed)));
        assert_eq!(map_row(&map, 3, 4), None);
    }
}

#[cfg(test)]
mod map_tests {
    use super::{HexView, cached_map};
    use gpui_kit::{AppContext as _, Modifiers, TestAppContext, point, px, size};
    use platzwart_core::byte_map::Class;
    use platzwart_core::text::Stamp;

    /// Zero bytes, then noise, then text: the map shows each – and the
    /// pointer over it tells the block below the rows; taken away, the
    /// line tells the selection again. The map is kept for the file as it
    /// is, not once it is changed.
    #[gpui_kit::test]
    fn a_map_of_the_whole_file(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-hex-map-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("drei.platzwart-bin");
        let mut x = 99u64;
        let mut bytes = vec![0u8; 64 * 1024];
        bytes.extend((0..64 * 1024).map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        }));
        bytes.extend("Eine Zeile Text.\n".repeat(4096).as_bytes()[..64 * 1024].iter());
        std::fs::write(&file, &bytes).unwrap();
        cx.update(gpui_kit::init);
        let len = bytes.len() as u64;
        let (view, cx) = cx.add_window_view(|window, cx| HexView::new(file.clone(), len, window, cx));
        cx.simulate_resize(size(px(700.), px(480.)));
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            let map = v.byte_map().expect("worked out");
            assert_eq!(map.blocks.len(), 48);
            let at = |ix: usize| map.blocks[ix].expect("every block");
            assert_eq!((at(0).class, at(15).entropy), (Class::Zero, 0.0));
            assert_eq!((at(24).random_like(), at(24).sampled), (Some(true), false));
            assert_eq!(at(40).class, Class::Text);
            assert!(v.status().starts_with("Offset 0x0"), "{}", v.status());
        });

        let track = cx.debug_bounds("hex-track").expect("the map");
        let over = |share: f32| track.origin + point(track.size.width / 2., track.size.height * share);
        cx.simulate_mouse_move(over(0.85), None, Modifiers::none());
        let status = view.read_with(cx, |v, _| v.status());
        assert!(status.starts_with("0x28000–0x28FFF") && status.contains("mostly text (ASCII)") && status.contains("Entropy"), "{status}");
        cx.simulate_mouse_move(over(0.5), None, Modifiers::none());
        let status = view.read_with(cx, |v, _| v.status());
        assert!(status.contains("like random") && status.contains("bits/byte"), "{status}");
        cx.simulate_mouse_move(over(0.1), None, Modifiers::none());
        let status = view.read_with(cx, |v, _| v.status());
        assert!(status.contains("mostly zero bytes") && status.contains("00 (100.0 %)"), "{status}");
        let rows = cx.debug_bounds("hex-rows").unwrap();
        cx.simulate_mouse_move(rows.center(), None, Modifiers::none());
        assert!(view.read_with(cx, |v, _| v.status()).starts_with("Offset"));

        // Kept, for the file as it is.
        let stamp = Stamp::of(&file).unwrap();
        let kept = cached_map(&file, stamp).expect("kept");
        assert_eq!(Some(&*kept), view.read_with(cx, |v, _| v.byte_map().cloned()).as_ref());
        let again = cx.update(|window, cx| cx.new(|cx| HexView::new(file.clone(), len, window, cx)));
        cx.run_until_parked();
        assert!(again.read_with(cx, |v, _| v.map.as_ref().is_some_and(|map| std::sync::Arc::ptr_eq(map, &kept))), "the one kept");
        std::fs::write(&file, b"anders").unwrap();
        assert!(cached_map(&file, Stamp::of(&file).unwrap()).is_none(), "not for the file changed");
        std::fs::remove_dir_all(&dir).ok();
    }
}
