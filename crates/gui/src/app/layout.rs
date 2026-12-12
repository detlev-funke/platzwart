//! The layout of the docks: saved and restored.

use super::*;

/// How long the layout stays as it is before it is written.
const LAYOUT_SETTLES: Duration = Duration::from_secs(1);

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
        let (first_preview, more_previews) = self.preview_pins(cx);
        Layout {
            left: size(DockPlacement::Left),
            right: size(DockPlacement::Right),
            bottom: size(DockPlacement::Bottom),
            folders: self.panel_open(PanelKind::Folders, cx),
            treemap: self.panel_open(PanelKind::Treemap, cx),
            details: self.panel_open(PanelKind::Details, cx),
            preview: self.panel_open(PanelKind::Preview, cx),
            console: self.panel_open(PanelKind::Console, cx),
            changes: self.panel_open(PanelKind::Changes, cx),
            right_split,
            first_preview,
            more_previews,
        }
    }

    /// Writes the layout when it changed (checked on every tick) – once it
    /// stays as it is for a moment, so dragging a dock's edge writes once,
    /// after it; and on a thread, so the window never waits for the disk.
    pub(super) fn save_layout(&mut self, cx: &App) {
        let layout = self.current_layout(cx);
        let text = layout.to_text();
        if text == self.layout_saved {
            self.layout_changed = None;
            return;
        }
        let now = cx.background_executor().now();
        match &self.layout_changed {
            Some((was, since)) if *was == layout => {
                if now.duration_since(*since) < LAYOUT_SETTLES {
                    return;
                }
            }
            _ => {
                self.layout_changed = Some((layout, now));
                return;
            }
        }
        self.layout_changed = None;
        self.layout_saved = text;
        self.layout_sent = Some(layout.clone());
        let stamp = Layout::stamp();
        cx.background_executor().spawn(async move {
            layout.save_stamped(stamp);
        }).detach();
    }

    /// The window closes, or Platzwart quits: what the layout became is
    /// written now – not yet written, or maybe not by its thread. Returns
    /// the layout written.
    pub(super) fn flush_layout(&mut self) -> Option<Layout> {
        let (changed, sent) = (self.layout_changed.take(), self.layout_sent.take());
        let layout = changed.map(|(layout, _)| layout).or(sent)?;
        layout.save_stamped(Layout::stamp());
        Some(layout)
    }

    /// Back to the layout of the last run (at startup).
    pub(super) fn restore_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = Layout::load() else { return };
        self.apply_layout(layout, window, cx);
    }

    /// Opens the panels and previews of `layout` and sizes the docks so.
    pub(super) fn apply_layout(&mut self, layout: Layout, window: &mut Window, cx: &mut Context<Self>) {
        // Pinned first: opened, the first preview would show the selection.
        Self::set_preview_pin(&self.preview, &layout.first_preview, cx);
        for (kind, open) in [
            (PanelKind::Folders, layout.folders),
            (PanelKind::Treemap, layout.treemap),
            (PanelKind::Details, layout.details),
            (PanelKind::Preview, layout.preview),
            (PanelKind::Console, layout.console),
            (PanelKind::Changes, layout.changes),
        ] {
            if open != self.panel_open(kind, cx) {
                self.set_panel_open(kind, open, window, cx);
            }
        }
        for pin in &layout.more_previews {
            let preview = self.add_preview(window, cx);
            Self::set_preview_pin(&preview, pin, cx);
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
