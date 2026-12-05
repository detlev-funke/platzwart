//! The dock area: keeping the docks tidy.

use super::*;

impl Platzwart {
    /// A dock whose last panel was closed or dragged away folds up; one that
    /// gets a panel opens again (keeping its size).
    pub(super) fn tidy_docks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.update(cx, |area, cx| {
            for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom] {
                if !area.has_dock(placement) {
                    continue;
                }
                let empty = area.is_empty(placement, cx);
                if empty == area.is_dock_open(placement) {
                    area.toggle_dock(placement, window, cx);
                }
            }
        });
    }
}
