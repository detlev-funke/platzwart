//! Marking a range by dragging from the empty area below the remote
//! list's rows, as in the Files panel: the press lets go of the selection
//! (with Ctrl it stays), the range runs from the last row up to the row
//! under the pointer, and a rubber band shows where it was dragged.

use super::*;

/// A range being marked.
pub(super) struct Marquee {
    /// What stays selected besides the range (with Ctrl: what was).
    base: HashSet<String>,
    /// The row last marked to.
    last: Option<usize>,
    /// Where the press was and where the pointer is (window coordinates).
    band: (Point<Pixels>, Point<Pixels>),
}

impl RemotePanel {
    /// A press in the list no row took: below the last one. Lets go of the
    /// selection (with Ctrl it stays) and starts marking from there.
    pub(super) fn background_pressed(&mut self, modifiers: Modifiers, position: Point<Pixels>) -> bool {
        if std::mem::take(&mut self.press_on_row) {
            return false;
        }
        let additive = modifiers.control || modifiers.platform && cfg!(target_os = "macos");
        let base = if additive { self.selected.clone() } else { HashSet::new() };
        if !additive {
            self.selected.clear();
            (self.anchor, self.cursor) = (None, None);
        }
        self.marquee = Some(Marquee { base, last: None, band: (position, position) });
        true
    }

    /// The pointer moved over the row `ix` while marking: from the last
    /// row up to it. Whether there is something to draw anew.
    pub(super) fn extend_marquee(&mut self, ix: usize, position: Point<Pixels>, pressed: Option<MouseButton>) -> bool {
        let len = self.shown().len();
        let Some(marquee) = self.marquee.as_mut() else { return false };
        if pressed != Some(MouseButton::Left) {
            self.marquee = None;
            return true;
        }
        marquee.band.1 = position;
        if marquee.last == Some(ix) || len == 0 {
            // The band still moved.
            return true;
        }
        marquee.last = Some(ix);
        let mut selection = marquee.base.clone();
        let (from, to) = (len - 1, ix.min(len - 1));
        let shown = self.shown();
        selection.extend(shown[to..=from].iter().map(|e| e.path.clone()));
        let (anchor, cursor) = (shown[from].path.clone(), shown[to].path.clone());
        self.selected = selection;
        (self.anchor, self.cursor) = (Some(anchor), Some(cursor));
        true
    }

    /// The pointer moved anywhere over the list while marking: the band
    /// follows; the button up (outside, unseen): marking ends. Whether
    /// there is something to draw anew.
    pub(super) fn move_band(&mut self, position: Point<Pixels>, pressed: Option<MouseButton>) -> bool {
        let Some(marquee) = self.marquee.as_mut() else { return false };
        if pressed != Some(MouseButton::Left) {
            self.marquee = None;
            return true;
        }
        let moved = marquee.band.1 != position;
        marquee.band.1 = position;
        moved
    }

    /// The button went up: marking ends.
    pub(super) fn end_marquee(&mut self) -> bool {
        self.marquee.take().is_some()
    }

    /// The rubber band to draw, once it is more than a click.
    pub(super) fn band(&self) -> Option<Bounds<Pixels>> {
        let (start, end) = self.marquee.as_ref()?.band;
        let bounds = Bounds::from_corners(point(start.x.min(end.x), start.y.min(end.y)), point(start.x.max(end.x), start.y.max(end.y)));
        (bounds.size.width > px(3.) || bounds.size.height > px(3.)).then_some(bounds)
    }
}
