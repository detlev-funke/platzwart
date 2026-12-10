//! The remote list's keys, as in the Files panel: the arrows, Page Up/Down,
//! Home and End move the selection (with Shift from the anchor, with Ctrl
//! the cursor alone; Ctrl+Space puts the entry there in or out), Enter
//! opens, Backspace goes up, Ctrl+A selects all, Del deletes (after
//! asking), F2 renames in place, Ctrl+C copies (to download with a paste
//! in the Files panel), Ctrl+V uploads the local files copied, Escape lets
//! go of the selection (or of the search hits), and letters jump to a name.

use std::time::Instant;

use super::*;
use crate::model::Command;
use crate::type_ahead;

/// Rows Page Up / Page Down move.
const PAGE_ROWS: isize = 10;

/// What a move with the keys does to the selection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Move {
    /// The entry moved to alone.
    Select,
    /// From the anchor to the entry moved to (Shift).
    Extend,
    /// Only the cursor (Ctrl).
    Cursor,
}

impl RemotePanel {
    /// A key in the list (not in the panel's text fields); whether it was
    /// one of the list's – then it goes no further, not to the window
    /// either (Escape there would put the Files panel's search aside).
    pub(super) fn on_list_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let now = Instant::now();
        if let Some(text) = type_ahead::typed(keystroke, self.typing.in_progress(now)) {
            let word = self.typing.push(text, now).to_owned();
            self.jump_to(&word, cx);
            return true;
        }
        // Any other key ends the word.
        self.typing.clear();
        let step = match keystroke.key.as_str() {
            "down" => Some(1),
            "up" => Some(-1),
            "pagedown" => Some(PAGE_ROWS),
            "pageup" => Some(-PAGE_ROWS),
            "home" => Some(isize::MIN / 2),
            "end" => Some(isize::MAX / 2),
            _ => None,
        };
        if let Some(step) = step.filter(|_| !m.alt) {
            let how = if m.shift {
                Move::Extend
            } else if ctrl {
                Move::Cursor
            } else {
                Move::Select
            };
            self.move_by(step, how, cx);
            return true;
        }
        if keystroke.key == "space" && ctrl && !m.alt && !m.shift {
            if let Some(path) = self.cursor.clone().filter(|c| self.index_of(c).is_some()) {
                if !self.selected.remove(&path) {
                    self.selected.insert(path);
                }
                cx.notify();
            }
            return true;
        }
        if let Some(command) = crate::model::command_for_key(keystroke) {
            match command {
                Command::Rename => {
                    if let Some(entry) = self.to_rename() {
                        self.rename(entry, window, cx);
                    }
                }
                // Nothing on the host goes to a Recycle Bin: both ask, and
                // delete for good.
                Command::Trash | Command::Delete => self.delete(window, cx),
                // Copied to be downloaded by a paste in the Files panel;
                // pasted here: local files uploaded.
                Command::Copy | Command::Cut => self.copy_selection(cx),
                Command::Paste => self.paste_here(cx),
                _ => return false,
            }
            return true;
        }
        let plain = !(ctrl || m.alt || m.shift);
        match keystroke.key.as_str() {
            "a" if ctrl && !m.alt && !m.shift => {
                self.selected = self.shown().iter().map(|e| e.path.clone()).collect();
                cx.notify();
            }
            "enter" if plain => {
                let at_cursor = self.cursor.as_deref().and_then(|c| self.index_of(c));
                let target = at_cursor.or_else(|| self.shown().iter().position(|e| self.selected.contains(&e.path)));
                if let Some(entry) = target.and_then(|ix| self.shown().get(ix).cloned()) {
                    self.open(entry, cx);
                }
            }
            "backspace" if plain => self.go_up(cx),
            "escape" if plain => {
                if self.hits.is_some() {
                    // The folder again, the search field emptied.
                    self.hits = None;
                    self.refilter();
                    (self.anchor, self.cursor) = (None, None);
                    self.selected.clear();
                    self.search.update(cx, |input, cx| input.set_value("", window, cx));
                    self.status = Some(trn!(self.entries.len(), "{n} item", "{n} items"));
                } else {
                    self.selected.clear();
                }
                cx.notify();
            }
            _ => return false,
        }
        true
    }

    /// The window's own shortcuts while the focus is in this panel, in its
    /// text fields too: meant for the host. F5 reads the folder again,
    /// Ctrl+Shift+N makes a folder, Alt+←/→/↑ go back, forward and up;
    /// Ctrl+Alt+N (a text document) has nothing to make here. Whether it
    /// was one of them – then the Files panel does not get it.
    pub fn on_window_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let ready = matches!(self.state, State::Ready) && self.busy.is_none();
        match (keystroke.key.as_str(), ctrl, m.shift, m.alt) {
            ("f5", false, _, _) => {
                if ready {
                    self.refresh(cx);
                }
            }
            ("n", true, true, _) => {
                if ready && self.hits.is_none() && self.editing.is_none() {
                    self.new_folder(window, cx);
                }
            }
            ("n", true, false, true) => {}
            ("up", false, _, true) => {
                if ready {
                    self.go_up(cx);
                }
            }
            ("left", false, _, true) => {
                if ready {
                    self.go_history(false, cx);
                }
            }
            ("right", false, _, true) => {
                if ready {
                    self.go_history(true, cx);
                }
            }
            _ => return false,
        }
        true
    }

    /// Moves the cursor `step` rows (far: to the first or the last), and
    /// the selection with it as `how` says; the row comes into sight.
    pub(super) fn move_by(&mut self, step: isize, how: Move, cx: &mut Context<Self>) {
        let len = self.shown().len() as isize;
        if len == 0 {
            return;
        }
        let to = match self.cursor.as_deref().and_then(|c| self.index_of(c)) {
            Some(ix) => (ix as isize).saturating_add(step),
            // Nothing there yet: down as from above the first (↓ the
            // first), up as from below the last (↑ the last, Home the
            // first).
            None if step > 0 => step - 1,
            None => len.saturating_add(step),
        }
        .clamp(0, len - 1) as usize;
        self.move_to(to, how, cx);
    }

    fn move_to(&mut self, to: usize, how: Move, cx: &mut Context<Self>) {
        let Some(path) = self.shown().get(to).map(|e| e.path.clone()) else { return };
        match how {
            Move::Select => {
                self.selected = HashSet::from([path.clone()]);
                self.anchor = Some(path.clone());
            }
            Move::Extend => {
                let from = self.anchor.as_deref().and_then(|a| self.index_of(a)).unwrap_or(to);
                let (a, b) = (from.min(to), from.max(to));
                self.selected = self.shown()[a..=b].iter().map(|e| e.path.clone()).collect();
                if self.anchor.is_none() {
                    self.anchor = Some(path.clone());
                }
            }
            Move::Cursor => {}
        }
        self.cursor = Some(path);
        self.scroll.scroll_to_item(to, ScrollStrategy::Top);
        cx.notify();
    }

    /// The first entry whose name starts with `word` (see
    /// `type_ahead::pick`), selected and in sight; none such: as it was.
    fn jump_to(&mut self, word: &str, cx: &mut Context<Self>) {
        let current = self.cursor.as_deref().and_then(|c| self.index_of(c));
        if let Some(ix) = type_ahead::pick(word, self.shown().iter().map(|e| e.name.as_str()), current) {
            self.move_to(ix, Move::Select, cx);
        }
    }

    /// A folder opened here, a file downloaded and opened with its program.
    pub(super) fn open(&mut self, entry: Entry, cx: &mut Context<Self>) {
        if entry.is_dir {
            self.open_dir(entry.path, cx);
        } else {
            self.open_file(entry, cx);
        }
    }

    /// Back to the folder left last, or `forward` again.
    pub(super) fn go_history(&mut self, forward: bool, cx: &mut Context<Self>) {
        let (list, how) = if forward { (&self.forward, Visit::Forward) } else { (&self.back, Visit::Back) };
        if let Some(path) = list.last().cloned() {
            self.visit(path, how, cx);
        }
    }

    /// Up to the folder above (not above `/`).
    pub(super) fn go_up(&mut self, cx: &mut Context<Self>) {
        if !self.path.is_empty() && self.path != "/" {
            let up = parent(&self.path);
            self.open_dir(up, cx);
        }
    }
}
