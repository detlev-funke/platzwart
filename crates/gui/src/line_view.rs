//! The preview's view of large text files (and of a binary file's
//! characters): read-only, any size. A background thread counts the rows
//! first – a row is a line, or a part of one too long – and keeps where
//! every 64th begins; the rows shown are read from there, so only what is
//! shown is in memory. Rows are counted in `u64` and scrolled by the view
//! itself (gpui's `f32` pixels would not reach the end of a large file).
//! While the rows are counted, those counted can be seen already.
//!
//! A click selects a row, Shift+click or dragging more; the arrow keys,
//! Page Up/Down, Home/End (with Ctrl: the file's start and end) move, with
//! Shift they select; Ctrl+C copies the rows selected, Ctrl+A selects all.
//! Shift with the wheel (or a touchpad's sideways move) and Left/Right
//! scroll sideways.

use std::cell::Cell;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use platzwart_core::format;
use platzwart_core::text::{self, Encoding, LineEnding};

use crate::hex_view::{Metrics, metrics};

/// A line of text longer than this many bytes is shown in rows of this length.
const MAX_ROW: usize = 2000;
/// A binary file's rows: lines are rare in it.
const BINARY_ROW: usize = 128;
/// Where every this many-th row begins is kept.
const SPARSE: u64 = 64;
/// Counted at a time on the background thread.
const CHUNK: usize = 4 * 1024 * 1024;
/// Copied at most.
const MAX_COPY: u64 = 16 * 1024 * 1024;
const PAD: f32 = 8.0;
/// Spaces a tab stands for.
const TAB: usize = 4;

/// How the bytes are cut into characters, for finding where rows end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// UTF-8: a row is never cut inside a character.
    Utf8,
    /// A code page (of one byte a character, or more: Shift_JIS, GBK …;
    /// cut anywhere).
    Byte,
    Utf16Le,
    Utf16Be,
}

impl Unit {
    pub fn of(encoding: Encoding) -> Self {
        match encoding {
            Encoding::Utf8 => Unit::Utf8,
            Encoding::Utf16Le => Unit::Utf16Le,
            Encoding::Utf16Be => Unit::Utf16Be,
            _ => Unit::Byte,
        }
    }

    fn width(self) -> u64 {
        if matches!(self, Unit::Utf16Le | Unit::Utf16Be) { 2 } else { 1 }
    }
}

/// How a row ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Newline {
    /// Not at all: the line goes on in the next row (or the file ends).
    None,
    Lf,
    CrLf,
    Cr,
}

/// A row of the file: its bytes `start..content_end`, then its line break
/// up to `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub start: u64,
    pub content_end: u64,
    pub end: u64,
    pub newline: Newline,
}

/// Cuts bytes fed to it into rows (lines, or parts of long ones).
#[derive(Clone, Debug)]
pub struct Splitter {
    unit: Unit,
    max_row: usize,
    row_start: u64,
    row_len: usize,
    /// A carriage return just seen: the row ends there (or after the line
    /// feed that may follow).
    cr_at: Option<u64>,
    /// The first byte of a unit of two.
    carry: Option<u8>,
    /// The offset of the next byte fed.
    pos: u64,
}

impl Splitter {
    pub fn new(unit: Unit, max_row: usize, start: u64) -> Self {
        Self { unit, max_row, row_start: start, row_len: 0, cr_at: None, carry: None, pos: start }
    }

    /// Feeds the next bytes; `emit` gets each row as it ends and says
    /// whether to go on. False if it said stop.
    pub fn feed(&mut self, bytes: &[u8], emit: &mut impl FnMut(Row) -> bool) -> bool {
        let width = self.unit.width();
        let mut ix = 0;
        while ix < bytes.len() {
            let unit = match self.unit {
                Unit::Utf8 | Unit::Byte => {
                    ix += 1;
                    u16::from(bytes[ix - 1])
                }
                Unit::Utf16Le | Unit::Utf16Be => {
                    let pair = match self.carry.take() {
                        Some(first) => {
                            ix += 1;
                            [first, bytes[ix - 1]]
                        }
                        None if ix + 1 < bytes.len() => {
                            ix += 2;
                            [bytes[ix - 2], bytes[ix - 1]]
                        }
                        None => {
                            self.carry = Some(bytes[ix]);
                            ix += 1;
                            continue;
                        }
                    };
                    if self.unit == Unit::Utf16Le { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) }
                }
            };
            let start = self.pos;
            self.pos += width;
            let end = self.pos;
            if let Some(cr) = self.cr_at.take() {
                if unit == u16::from(b'\n') {
                    let row = Row { start: self.row_start, content_end: cr, end, newline: Newline::CrLf };
                    self.row_start = end;
                    self.row_len = 0;
                    if !emit(row) {
                        return false;
                    }
                    continue;
                }
                let row = Row { start: self.row_start, content_end: cr, end: start, newline: Newline::Cr };
                self.row_start = start;
                self.row_len = 0;
                if !emit(row) {
                    return false;
                }
            }
            if unit == u16::from(b'\n') {
                let row = Row { start: self.row_start, content_end: start, end, newline: Newline::Lf };
                self.row_start = end;
                self.row_len = 0;
                if !emit(row) {
                    return false;
                }
                continue;
            }
            if unit == u16::from(b'\r') {
                self.cr_at = Some(start);
                continue;
            }
            if self.row_len >= self.max_row && self.starts_character(unit) {
                let row = Row { start: self.row_start, content_end: start, end: start, newline: Newline::None };
                self.row_start = start;
                self.row_len = 0;
                if !emit(row) {
                    return false;
                }
            }
            self.row_len += width as usize;
        }
        true
    }

    /// The file ended: the last row, if anything is left of it.
    pub fn finish(&mut self, emit: &mut impl FnMut(Row) -> bool) {
        let width = self.unit.width();
        if let Some(cr) = self.cr_at.take() {
            emit(Row { start: self.row_start, content_end: cr, end: cr + width, newline: Newline::Cr });
        } else if self.row_len > 0 {
            emit(Row { start: self.row_start, content_end: self.pos, end: self.pos, newline: Newline::None });
        }
        self.row_start = self.pos;
        self.row_len = 0;
    }

    fn starts_character(&self, unit: u16) -> bool {
        match self.unit {
            Unit::Utf8 => unit & 0xC0 != 0x80,
            Unit::Byte => true,
            Unit::Utf16Le | Unit::Utf16Be => !(0xDC00..=0xDFFF).contains(&unit),
        }
    }
}

/// Where a row begins, kept for every [`SPARSE`]-th row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub offset: u64,
    /// The line it belongs to (from 0).
    pub line: u64,
    /// It begins that line (is not the rest of a long one).
    pub starts_line: bool,
}

/// What counting the rows found so far.
#[derive(Clone, Debug, Default)]
pub struct Index {
    pub checkpoints: Vec<Checkpoint>,
    pub rows: u64,
    pub lines: u64,
    /// The file's size, and how much of it is counted.
    pub len: u64,
    pub counted: u64,
    pub done: bool,
    pub error: Option<String>,
    lf: bool,
    crlf: bool,
    cr: bool,
}

impl Index {
    /// How the lines end, as far as counted.
    pub fn line_ending(&self) -> LineEnding {
        match (self.lf, self.crlf, self.cr) {
            (false, false, false) => LineEnding::None,
            (true, false, false) => LineEnding::Lf,
            (false, true, false) => LineEnding::CrLf,
            (false, false, true) => LineEnding::Cr,
            _ => LineEnding::Mixed,
        }
    }

    /// The checkpoint at or before `row`, and its row.
    pub fn before(&self, row: u64) -> (Checkpoint, u64) {
        let ix = ((row / SPARSE) as usize).min(self.checkpoints.len().saturating_sub(1));
        let checkpoint = self.checkpoints.get(ix).copied().unwrap_or(Checkpoint { offset: 0, line: 0, starts_line: true });
        (checkpoint, ix as u64 * SPARSE)
    }
}

/// The file, and how it is read.
#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    /// Where the text begins (after a byte order mark).
    pub start: u64,
    pub encoding: Encoding,
    /// A binary file's characters (control characters as `·`, short rows).
    pub binary: bool,
}

impl Source {
    fn unit(&self) -> Unit {
        Unit::of(self.encoding)
    }

    fn max_row(&self) -> usize {
        if self.binary { BINARY_ROW } else { MAX_ROW }
    }
}

/// Counts the rows of a file, a chunk at a time (on a background thread),
/// into an [`Index`] the view reads.
pub struct Counter {
    file: File,
    splitter: Splitter,
    /// The line of the next row, and whether it begins one.
    line: u64,
    starts_line: bool,
    index: Arc<Mutex<Index>>,
    buffer: Vec<u8>,
}

impl Counter {
    pub fn new(source: &Source, index: Arc<Mutex<Index>>) -> std::io::Result<Self> {
        let mut file = File::open(&source.path)?;
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(source.start))?;
        *lock(&index) = Index {
            checkpoints: vec![Checkpoint { offset: source.start, line: 0, starts_line: true }],
            len,
            counted: source.start.min(len),
            ..Index::default()
        };
        let splitter = Splitter::new(source.unit(), source.max_row(), source.start);
        Ok(Self { file, splitter, line: 0, starts_line: true, index, buffer: vec![0; CHUNK] })
    }

    /// Counts the next chunk; true once the whole file is counted.
    pub fn step(&mut self) -> bool {
        let read = self.file.read(&mut self.buffer);
        let mut index = lock(&self.index);
        let read = match read {
            Ok(read) => read,
            Err(err) => {
                index.error = Some(err.to_string());
                index.done = true;
                return true;
            }
        };
        let (line, starts_line) = (&mut self.line, &mut self.starts_line);
        let mut emit = |row: Row| {
            count_row(&mut index, row, line, starts_line);
            true
        };
        if read == 0 {
            self.splitter.finish(&mut emit);
            index.counted = index.len;
            index.done = true;
            return true;
        }
        self.splitter.feed(&self.buffer[..read], &mut emit);
        index.counted += read as u64;
        false
    }
}

fn lock(index: &Mutex<Index>) -> MutexGuard<'_, Index> {
    index.lock().unwrap_or_else(PoisonError::into_inner)
}

fn count_row(index: &mut Index, row: Row, line: &mut u64, starts_line: &mut bool) {
    index.rows += 1;
    match row.newline {
        Newline::None => *starts_line = false,
        newline => {
            *line += 1;
            *starts_line = true;
            match newline {
                Newline::Lf => index.lf = true,
                Newline::CrLf => index.crlf = true,
                _ => index.cr = true,
            }
        }
    }
    index.lines = *line + u64::from(!*starts_line);
    if index.rows.is_multiple_of(SPARSE) {
        index.checkpoints.push(Checkpoint { offset: row.end, line: *line, starts_line: *starts_line });
    }
}

/// A row as shown: its text (tabs as spaces), its line's number (from 0)
/// if it begins one.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub text: SharedString,
    pub line: Option<u64>,
}

/// Reads rows `rows` of the file (blocking), from `checkpoint` (row
/// `from`) on, no more than `total` (those counted). `None` if they take
/// more than `max_bytes`.
pub fn read_rows(source: &Source, (checkpoint, from): (Checkpoint, u64), rows: Range<u64>, total: u64, max_bytes: u64) -> std::io::Result<Option<Vec<Shown>>> {
    let rows = rows.start.max(from)..rows.end.min(total);
    if rows.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let mut file = File::open(&source.path)?;
    file.seek(SeekFrom::Start(checkpoint.offset))?;
    let mut splitter = Splitter::new(source.unit(), source.max_row(), checkpoint.offset);
    let mut row = from;
    let (mut line, mut starts_line) = (checkpoint.line, checkpoint.starts_line);
    let mut found: Vec<(Row, Option<u64>)> = Vec::new();
    let mut too_much = false;
    let mut emit = |r: Row| {
        if row >= rows.start {
            if found.first().is_some_and(|(first, _)| r.content_end - first.start > max_bytes) {
                too_much = true;
                return false;
            }
            found.push((r, starts_line.then_some(line)));
        }
        row += 1;
        starts_line = r.newline != Newline::None;
        line += u64::from(starts_line);
        row < rows.end
    };
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            splitter.finish(&mut emit);
            break;
        }
        if !splitter.feed(&buffer[..read], &mut emit) {
            break;
        }
    }
    if too_much {
        return Ok(None);
    }
    let (Some((first, _)), Some((last, _))) = (found.first(), found.last()) else { return Ok(Some(Vec::new())) };
    let span = crate::hex_view::read_at(&source.path, first.start, (last.content_end - first.start) as usize)?;
    Ok(Some(
        found
            .iter()
            .map(|(r, line)| {
                let from = ((r.start - first.start) as usize).min(span.len());
                let to = ((r.content_end - first.start) as usize).min(span.len());
                Shown { text: shown_text(&span[from..to], source.encoding).into(), line: *line }
            })
            .collect(),
    ))
}

/// A row's bytes as text: tabs as spaces, control characters as `·`.
pub fn shown_text(bytes: &[u8], encoding: Encoding) -> String {
    let decoded = text::decode_as(bytes, encoding).text;
    let mut out = String::with_capacity(decoded.len());
    let mut column = 0;
    for c in decoded.chars() {
        if c == '\t' {
            let spaces = TAB - column % TAB;
            out.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
            continue;
        }
        out.push(if c.is_control() { '·' } else { c });
        column += 1;
    }
    out
}

pub struct LineView {
    source: Source,
    focus: FocusHandle,
    index: Arc<Mutex<Index>>,
    /// The first row shown, rows that fit (measured last).
    first: u64,
    fit: usize,
    /// Scrolling by less than a row adds up.
    scrolled: f32,
    /// Scrolled sideways.
    x: Pixels,
    /// Rows read, from this row on.
    rows: Option<(u64, Vec<Shown>)>,
    /// Being read (on a thread).
    reading: Option<(Range<u64>, Task<()>)>,
    anchor: u64,
    cursor: u64,
    /// The left button went down on the rows / on the bar beside them.
    selecting: bool,
    dragging: bool,
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    track: Rc<Cell<Option<Bounds<Pixels>>>>,
    message: Option<String>,
    _count: Task<()>,
    copying: Option<Task<()>>,
}

impl LineView {
    pub fn new(source: Source, cx: &mut Context<Self>) -> Self {
        let index = Arc::new(Mutex::new(Index::default()));
        let count = {
            let (source, index) = (source.clone(), index.clone());
            cx.spawn(async move |this, cx| {
                let opened = cx.background_executor().spawn({
                    let index = index.clone();
                    async move { Counter::new(&source, index) }
                });
                let mut counter = match opened.await {
                    Ok(counter) => counter,
                    Err(err) => {
                        let mut index = lock(&index);
                        index.error = Some(err.to_string());
                        index.done = true;
                        drop(index);
                        this.update(cx, |_, cx| cx.notify()).ok();
                        return;
                    }
                };
                loop {
                    let (back, done) = cx
                        .background_executor()
                        .spawn(async move {
                            let done = counter.step();
                            (counter, done)
                        })
                        .await;
                    counter = back;
                    if this.update(cx, |_, cx| cx.notify()).is_err() || done {
                        break;
                    }
                }
            })
        };
        Self {
            source,
            focus: cx.focus_handle(),
            index,
            first: 0,
            fit: 0,
            scrolled: 0.,
            x: px(0.),
            rows: None,
            reading: None,
            anchor: 0,
            cursor: 0,
            selecting: false,
            dragging: false,
            area: Rc::new(Cell::new(None)),
            track: Rc::new(Cell::new(None)),
            message: None,
            _count: count,
            copying: None,
        }
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        lock(&self.index)
    }

    /// How the lines end, as far as counted.
    pub fn line_ending(&self) -> LineEnding {
        self.index().line_ending()
    }

    /// Rows counted so far, and whether that is all.
    pub fn counted(&self) -> (u64, bool) {
        let index = self.index();
        (index.rows, index.done)
    }

    #[cfg(test)]
    pub fn first_row(&self) -> u64 {
        self.first
    }

    /// The rows selected.
    pub fn selection(&self) -> Range<u64> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor) + 1
    }

    /// The rows read that are shown now (for tests).
    #[cfg(test)]
    pub fn shown_rows(&self) -> Vec<Shown> {
        match &self.rows {
            Some((from, rows)) if *from <= self.first => rows.iter().skip((self.first - from) as usize).take(self.fit.max(1)).cloned().collect(),
            _ => Vec::new(),
        }
    }

    fn max_first(&self) -> u64 {
        self.counted().0.saturating_sub(self.fit.max(1) as u64)
    }

    fn scroll_to(&mut self, row: u64, cx: &mut Context<Self>) {
        let row = row.min(self.max_first());
        if row != self.first {
            self.first = row;
            cx.notify();
        }
    }

    fn reveal(&mut self, row: u64, cx: &mut Context<Self>) {
        let fit = self.fit.max(1) as u64;
        if row < self.first {
            self.scroll_to(row, cx);
        } else if row >= self.first + fit {
            self.scroll_to(row + 1 - fit, cx);
        }
    }

    fn select(&mut self, row: u64, extend: bool, cx: &mut Context<Self>) {
        let row = row.min(self.counted().0.saturating_sub(1));
        self.cursor = row;
        if !extend {
            self.anchor = row;
        }
        self.reveal(row, cx);
        cx.notify();
    }

    /// Reads the rows around those shown, unless they are read or being read.
    fn want_rows(&mut self, cx: &mut Context<Self>) {
        let fit = self.fit.max(1) as u64;
        let (total, spot) = {
            let index = self.index();
            (index.rows, index.before(self.first.saturating_sub(fit)))
        };
        let needed = self.first..(self.first + fit + 1).min(total);
        if needed.is_empty() {
            return;
        }
        let covers = |range: Range<u64>| range.start <= needed.start && range.end >= needed.end;
        if let Some((from, rows)) = &self.rows
            && covers(*from..from + rows.len() as u64)
        {
            return;
        }
        if self.reading.as_ref().is_some_and(|(range, _)| covers(range.clone())) {
            return;
        }
        // Those shown, and a page before and after them.
        let range = self.first.saturating_sub(fit)..(self.first + 2 * fit + 1).min(total);
        let source = self.source.clone();
        let task = cx.spawn({
            let range = range.clone();
            async move |this, cx| {
                let read = cx
                    .background_executor()
                    .spawn({
                        let range = range.clone();
                        async move { read_rows(&source, spot, range, total, u64::MAX) }
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.reading = None;
                    match read {
                        Ok(rows) => this.rows = Some((range.start, rows.unwrap_or_default())),
                        Err(err) => this.message = Some(tr!("Could not read the file: {error}", error = err)),
                    }
                    cx.notify();
                })
                .ok();
            }
        });
        self.reading = Some((range, task));
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let range = self.selection();
        let (total, spot) = {
            let index = self.index();
            (index.rows, index.before(range.start))
        };
        let source = self.source.clone();
        self.copying = Some(cx.spawn(async move |this, cx| {
            let read = cx.background_executor().spawn(async move { read_rows(&source, spot, range, total, MAX_COPY) }).await;
            this.update(cx, |this, cx| {
                match read {
                    Ok(Some(rows)) => {
                        let text = rows.iter().map(|r| r.text.as_ref()).collect::<Vec<_>>().join("\n");
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    Ok(None) => this.message = Some(tr!("Too much to copy: at most {size}.", size = format::bytes(MAX_COPY))),
                    Err(err) => this.message = Some(tr!("Could not read the file: {error}", error = err)),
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
        let page = self.fit.max(1) as u64;
        let last = self.counted().0.saturating_sub(1);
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
            "left" | "right" => {
                let step = metrics(window, cx).cell * 8.;
                self.x = if k.key == "left" { (self.x - step).max(px(0.)) } else { self.x + step };
                cx.notify();
                return cx.stop_propagation();
            }
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(last),
            "pageup" => at.saturating_sub(page),
            "pagedown" => at.saturating_add(page).min(last),
            "home" if ctrl => 0,
            "end" if ctrl => last,
            "home" => {
                self.x = px(0.);
                cx.notify();
                return cx.stop_propagation();
            }
            _ => return,
        };
        self.message = None;
        self.select(to, shift, cx);
        cx.stop_propagation();
    }

    fn row_at(&self, position: Point<Pixels>, m: &Metrics) -> Option<u64> {
        let area = self.area.get()?;
        let y = f32::from(position.y - area.origin.y - px(PAD)) / f32::from(m.line);
        Some(if y < 0. { self.first.saturating_sub(1) } else { self.first + y as u64 })
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.message = None;
        let m = metrics(window, cx);
        if let Some(row) = self.row_at(event.position, &m) {
            self.selecting = true;
            self.select(row, event.modifiers.shift, cx);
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
            if let Some(row) = self.row_at(event.position, &m) {
                self.select(row, true, cx);
            }
        }
    }

    /// The bar beside the rows was clicked or dragged at `position`: there
    /// in the file.
    fn track_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(track) = self.track.get() else { return };
        let height = f32::from(track.size.height).max(1.);
        let at = f64::from((f32::from(position.y - track.origin.y) / height).clamp(0., 1.));
        let row = (at * self.counted().0 as f64) as u64;
        self.scroll_to(row.saturating_sub(self.fit as u64 / 2), cx);
    }

    fn scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = metrics(window, cx);
        let delta = event.delta.pixel_delta(m.line);
        let (dx, dy) = if event.modifiers.shift { (delta.y, px(0.)) } else { (delta.x, delta.y) };
        if dx != px(0.) {
            self.x = (self.x - dx).max(px(0.));
            cx.notify();
        }
        self.scrolled += f32::from(dy) / f32::from(m.line);
        let rows = self.scrolled.trunc();
        if rows != 0. {
            self.scrolled -= rows;
            let row = if rows > 0. { self.first.saturating_sub(rows as u64) } else { self.first.saturating_add((-rows) as u64) };
            self.scroll_to(row, cx);
        }
        cx.stop_propagation();
    }

    /// What the line below says: how many lines, the rows selected –
    /// while counting, how far it got.
    pub fn status(&self) -> String {
        if let Some(message) = &self.message {
            return message.clone();
        }
        let index = self.index();
        if let Some(error) = &index.error {
            return tr!("Could not read the file: {error}", error = error);
        }
        let lines = trn!(index.lines, "{n} line", "{n} lines");
        if !index.done {
            let percent = (index.counted.min(index.len) * 100 / index.len.max(1)).min(99);
            return tr!("Counting the lines … {percent} % ({lines} so far)", percent = percent, lines = lines);
        }
        let selection = self.selection();
        let count = selection.end - selection.start;
        if count > 1 { format!("{} · {lines}", trn!(count, "{n} row selected", "{n} rows selected")) } else { lines }
    }
}

impl Focusable for LineView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for LineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let m = metrics(window, cx);
        if let Some(area) = self.area.get() {
            let height = f32::from(area.size.height) - 2. * PAD;
            self.fit = (height / f32::from(m.line)).floor().max(1.) as usize;
        }
        self.first = self.first.min(self.max_first());
        self.want_rows(cx);
        let theme = cx.theme().clone();
        let (total, done, lines) = {
            let index = self.index();
            (index.rows, index.done, index.lines)
        };
        let digits = format::count(lines.max(1)).chars().count().max(3);
        let gutter = m.cell * (digits + 2) as f32;
        let selection = self.selection();
        let mut numbers: Vec<AnyElement> = Vec::new();
        let mut rows: Vec<AnyElement> = Vec::new();
        for row in self.first..(self.first + self.fit as u64 + 1).min(total) {
            let read = match &self.rows {
                Some((from, rows)) if row >= *from => rows.get((row - from) as usize),
                _ => None,
            };
            let number = read.and_then(|r| r.line).map(|line| format::count(line + 1)).unwrap_or_default();
            numbers.push(div().h(m.line).w_full().text_right().pr(m.cell).child(number).into_any_element());
            rows.push(
                div()
                    .h(m.line)
                    .whitespace_nowrap()
                    .when(selection.contains(&row), |this| this.bg(theme.selection))
                    .child(read.map(|r| r.text.clone()).unwrap_or_default())
                    .into_any_element(),
            );
        }
        let area = self.area.clone();
        let rows_view = div()
            .id("line-rows")
            .debug_selector(|| "line-rows".into())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .font(m.font.clone())
            .text_size(m.font_size)
            .line_height(m.line)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| this.mouse_down(event, window, cx)))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| this.scroll(event, window, cx)))
            .child(
                h_flex()
                    .items_start()
                    .size_full()
                    .py(px(PAD))
                    .child(v_flex().flex_shrink_0().w(gutter).text_color(theme.muted_foreground).children(numbers))
                    .child(div().flex_1().min_w_0().h_full().overflow_hidden().child(v_flex().ml(-self.x).min_w_full().children(rows))),
            )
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
        let all = total.max(1) as f64;
        let thumb_top = (self.first as f64 / all) as f32;
        let thumb_height = ((self.fit as f64 / all) as f32).min(1.);
        let track = self.track.clone();
        let track_view = div()
            .id("line-track")
            .debug_selector(|| "line-track".into())
            .relative()
            .flex_shrink_0()
            .w(px(crate::hex_view::TRACK))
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
            .child(canvas(move |bounds, _, _| track.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full());
        let failed = self.message.is_some() || self.index().error.is_some();
        v_flex()
            .id("line-view")
            .key_context("LineView")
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
                    .id("line-status")
                    .debug_selector(|| "line-status".into())
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(if failed { theme.danger } else { theme.muted_foreground })
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .when(!done, |this| this.italic())
                    .child(self.status()),
            )
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's `test` would come along and stand in for the standard one.
    use super::{Counter, Index, Newline, Row, SPARSE, Source, Splitter, Unit, read_rows, shown_text};
    use platzwart_core::text::{Encoding, LineEnding};
    use std::sync::{Arc, Mutex};

    fn rows(unit: Unit, max_row: usize, bytes: &[u8], chunk: usize) -> Vec<Row> {
        let mut splitter = Splitter::new(unit, max_row, 0);
        let mut out = Vec::new();
        let mut emit = |row: Row| {
            out.push(row);
            true
        };
        for part in bytes.chunks(chunk.max(1)) {
            splitter.feed(part, &mut emit);
        }
        splitter.finish(&mut emit);
        out
    }

    fn spans(rows: &[Row]) -> Vec<(u64, u64, u64, Newline)> {
        rows.iter().map(|r| (r.start, r.content_end, r.end, r.newline)).collect()
    }

    /// Lines end at LF, CRLF and CR – also when the bytes come one by one;
    /// long lines are cut, but never inside a UTF-8 character.
    #[test]
    fn rows_of_lines() {
        let text = b"ab\ncd\r\nef\rgh";
        for chunk in [1, 2, 3, 100] {
            assert_eq!(
                spans(&rows(Unit::Utf8, 100, text, chunk)),
                [(0, 2, 3, Newline::Lf), (3, 5, 7, Newline::CrLf), (7, 9, 10, Newline::Cr), (10, 12, 12, Newline::None)],
                "pieces of {chunk}"
            );
        }
        assert_eq!(spans(&rows(Unit::Utf8, 100, b"a\r", 1)), [(0, 1, 2, Newline::Cr)]);
        assert_eq!(spans(&rows(Unit::Utf8, 100, b"a\n", 1)), [(0, 1, 2, Newline::Lf)], "no empty row after the last break");
        assert_eq!(spans(&rows(Unit::Utf8, 100, b"\n\n", 1)), [(0, 0, 1, Newline::Lf), (1, 1, 2, Newline::Lf)]);
        // "aää": a, then two bytes each: cut after the first ä, never inside it.
        assert_eq!(spans(&rows(Unit::Utf8, 2, "aää".as_bytes(), 1)), [(0, 3, 3, Newline::None), (3, 5, 5, Newline::None)]);
        assert_eq!(spans(&rows(Unit::Byte, 2, b"abcde", 1)), [(0, 2, 2, Newline::None), (2, 4, 4, Newline::None), (4, 5, 5, Newline::None)]);
    }

    /// UTF-16: line feeds are units of two bytes, also split across pieces.
    #[test]
    fn rows_of_utf16() {
        let le: Vec<u8> = "ab\r\nc\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        for chunk in [1, 3, 100] {
            assert_eq!(spans(&rows(Unit::Utf16Le, 100, &le, chunk)), [(0, 4, 8, Newline::CrLf), (8, 10, 12, Newline::Lf)], "pieces of {chunk}");
        }
        let be: Vec<u8> = "x\ny".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(spans(&rows(Unit::Utf16Be, 100, &be, 1)), [(0, 2, 4, Newline::Lf), (4, 6, 6, Newline::None)]);
        // A byte 0x0A in a character of UTF-16 is no line feed.
        let tricky: Vec<u8> = "\u{0A41}\u{410A}".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(rows(Unit::Utf16Le, 100, &tricky, 1).len(), 1);
    }

    /// Told to stop, the splitter stops.
    #[test]
    fn stops_when_told() {
        let mut splitter = Splitter::new(Unit::Utf8, 100, 0);
        let mut seen = 0;
        let going = splitter.feed(b"a\nb\nc\n", &mut |_| {
            seen += 1;
            seen < 2
        });
        assert_eq!((seen, going), (2, false));
    }

    /// Counted in chunks: rows, lines, where every 64th begins; then rows
    /// read from anywhere, with their lines' numbers (a long line in parts
    /// has its number once). Too many bytes are not read.
    #[test]
    fn counted_and_read() {
        let dir = std::env::temp_dir().join(format!("platzwart-lines-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.txt");
        let mut text = String::from("\u{feff}");
        for n in 0..1000 {
            text.push_str(&format!("Zeile {n}\tTab\r\n"));
        }
        text.push_str(&"x".repeat(4500));
        text.push_str("\r\nEnde");
        std::fs::write(&path, &text).unwrap();
        let source = Source { path: path.clone(), start: 3, encoding: Encoding::Utf8, binary: false };
        let index = Arc::new(Mutex::new(Index::default()));
        let mut counter = Counter::new(&source, index.clone()).unwrap();
        while !counter.step() {}
        let index = index.lock().unwrap().clone();
        assert!(index.done);
        assert_eq!((index.rows, index.lines), (1000 + 3 + 1, 1002));
        assert_eq!(index.checkpoints.len(), 1 + (1004 / SPARSE) as usize);
        assert_eq!(index.line_ending(), LineEnding::CrLf);

        let read = |rows: std::ops::Range<u64>, max: u64| read_rows(&source, index.before(rows.start), rows, index.rows, max).unwrap();
        let first = read(0..1, u64::MAX).unwrap();
        assert_eq!(first[0].text.as_ref(), "Zeile 0 Tab", "without the byte order mark; the tab to the next fourth column");
        let rows = read(998..1004, u64::MAX).unwrap();
        let shown: Vec<(&str, Option<u64>)> = rows.iter().map(|r| (&r.text[..r.text.len().min(12)], r.line)).collect();
        assert_eq!(
            shown,
            [("Zeile 998   ", Some(998)), ("Zeile 999   ", Some(999)), ("xxxxxxxxxxxx", Some(1000)), ("xxxxxxxxxxxx", None), ("xxxxxxxxxxxx", None), ("Ende", Some(1001))]
        );
        assert_eq!(rows[2].text.len() + rows[3].text.len() + rows[4].text.len(), 4500);
        assert!(read(5000..5010, u64::MAX).unwrap().is_empty());
        assert!(read(0..1004, 1000).is_none(), "too much");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn text_of_a_row() {
        assert_eq!(shown_text(b"a\tbc\td", Encoding::Utf8), "a   bc  d");
        assert_eq!(shown_text(b"\x00A\x01", Encoding::Utf8), "·A·");
        assert_eq!(shown_text(b"K\x94ln", Encoding::Dos850), "Köln");
    }
}
