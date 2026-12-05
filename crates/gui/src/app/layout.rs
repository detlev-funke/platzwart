//! The layout of the docks: saved and restored.

use super::*;

impl Platzwart {
    /// Which panels are open and how big the docks are, as shown now.
    pub(super) fn current_layout(&self, cx: &App) -> Layout {
        let dock = self.dock.read(cx);
        let size = |p: DockPlacement| dock.has_dock(p).then(|| dock.dock_size(p)).flatten().map(|s| s.as_f32());
        let right_split = dock
            .layout(DockPlacement::Right)
            .and_then(|tree| match tree.root().kind() {
                PaneRef::Split { sizes, .. } => sizes.iter().map(|s| s.map(|s| s.as_f32())).collect::<Option<Vec<f32>>>(),
                PaneRef::Tabs { .. } => None,
            })
            .unwrap_or_default();
        Layout {
            left: size(DockPlacement::Left),
            right: size(DockPlacement::Right),
            bottom: size(DockPlacement::Bottom),
            folders: self.panel_open(PanelKind::Folders, cx),
            treemap: self.panel_open(PanelKind::Treemap, cx),
            details: self.panel_open(PanelKind::Details, cx),
            preview: self.panel_open(PanelKind::Preview, cx),
            console: self.panel_open(PanelKind::Console, cx),
            right_split,
        }
    }

    /// Writes the layout when it changed (checked on every tick).
    pub(super) fn save_layout(&mut self, cx: &App) {
        let layout = self.current_layout(cx);
        let text = layout.to_text();
        if text != self.layout_saved {
            layout.save();
            self.layout_saved = text;
        }
    }

    /// Back to the layout of the last run (at startup).
    pub(super) fn restore_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = Layout::load() else { return };
        for (kind, open) in [
            (PanelKind::Folders, layout.folders),
            (PanelKind::Treemap, layout.treemap),
            (PanelKind::Details, layout.details),
            (PanelKind::Preview, layout.preview),
            (PanelKind::Console, layout.console),
        ] {
            if open != self.panel_open(kind, cx) {
                self.set_panel_open(kind, open, window, cx);
            }
        }
        self.dock.update(cx, |area, cx| {
            for (placement, size) in
                [(DockPlacement::Left, layout.left), (DockPlacement::Right, layout.right), (DockPlacement::Bottom, layout.bottom)]
            {
                if let Some(size) = size
                    && area.has_dock(placement)
                {
                    area.set_dock_size(placement, px(size), window, cx);
                }
            }
            let split = area.layout(DockPlacement::Right).and_then(|tree| match tree.root().kind() {
                PaneRef::Split { children, .. } if children.len() == layout.right_split.len() => Some(tree.root().id()),
                _ => None,
            });
            if let Some(node) = split {
                area.set_split_sizes(node, layout.right_split.iter().map(|&s| px(s)).collect(), window, cx);
            }
        });
        self.layout_saved = layout.to_text();
    }
}
