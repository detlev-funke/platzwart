//! The panels of [`PanelKind`]: their ids, whether each is open, opening and closing.

use super::*;

impl Platzwart {
    pub(super) fn panel_id(&self, kind: PanelKind) -> PanelId {
        match kind {
            PanelKind::Folders => PanelId::from(self.folders.entity_id()),
            PanelKind::Treemap => PanelId::from(self.treemap.entity_id()),
            PanelKind::Details => PanelId::from(self.details.entity_id()),
            PanelKind::Preview => PanelId::from(self.preview.entity_id()),
            PanelKind::Console => PanelId::from(self.console.entity_id()),
        }
    }

    pub(super) fn panel_open(&self, kind: PanelKind, cx: &App) -> bool {
        self.dock.read(cx).panel(self.panel_id(kind)).is_some()
    }

    pub(super) fn set_panel_open(&mut self, kind: PanelKind, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_open(kind, cx) == open {
            return;
        }
        // The first preview closed with text edited in it: saved or given up first.
        if kind == PanelKind::Preview && !open && self.preview.read(cx).is_dirty() {
            let (preview, weak) = (self.preview.clone(), cx.entity().downgrade());
            let then = move |window: &mut Window, cx: &mut App| {
                weak.update(cx, |this, cx| this.set_panel_open(kind, false, window, cx)).ok();
            };
            preview.update(cx, |p, cx| p.when_saved(Box::new(then), window, cx));
            return;
        }
        let (folders, treemap, details, preview, console) =
            (self.folders.clone(), self.treemap.clone(), self.details.clone(), self.preview.clone(), self.console.clone());
        self.dock.update(cx, |area, cx| match (kind, open) {
            (PanelKind::Folders, false) => area.remove_panel(folders, window, cx),
            (PanelKind::Treemap, false) => area.remove_panel(treemap, window, cx),
            (PanelKind::Details, false) => area.remove_panel(details, window, cx),
            (PanelKind::Preview, false) => area.remove_panel(preview, window, cx),
            (PanelKind::Console, false) => area.remove_panel(console, window, cx),
            (PanelKind::Folders, true) => area.add_panel_view(panel_handle(folders), DockPlacement::Left, None, window, cx),
            (PanelKind::Treemap, true) => area.add_panel_view(panel_handle(treemap), DockPlacement::Right, None, window, cx),
            (PanelKind::Details, true) => area.add_panel_view(panel_handle(details), DockPlacement::Right, None, window, cx),
            (PanelKind::Preview, true) => area.add_panel_view(panel_handle(preview), DockPlacement::Right, None, window, cx),
            (PanelKind::Console, true) => area.add_panel_view(panel_handle(console), DockPlacement::Bottom, None, window, cx),
        });
        self.tidy_docks(window, cx);
        // A preview opened shows the selection right away.
        if kind == PanelKind::Preview && open {
            self.update_details(cx);
        }
        // A console opened without one running starts one in the folder shown.
        if kind == PanelKind::Console && open && !self.console.read(cx).has_sessions() {
            let dir = self.current_folder_path().unwrap_or_default();
            self.console.update(cx, |c, cx| c.open_at(dir, window, cx));
        }
        cx.notify();
    }
}
