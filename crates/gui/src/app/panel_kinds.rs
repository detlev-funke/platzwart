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
            PanelKind::Changes => PanelId::from(self.changes.entity_id()),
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
        let (folders, treemap, details, preview, console, changes) = (
            self.folders.clone(),
            self.treemap.clone(),
            self.details.clone(),
            self.preview.clone(),
            self.console.clone(),
            self.changes.clone(),
        );
        self.dock.update(cx, |area, cx| match (kind, open) {
            (PanelKind::Folders, false) => area.remove_panel(folders, window, cx),
            (PanelKind::Treemap, false) => area.remove_panel(treemap, window, cx),
            (PanelKind::Details, false) => area.remove_panel(details, window, cx),
            (PanelKind::Preview, false) => area.remove_panel(preview, window, cx),
            (PanelKind::Console, false) => area.remove_panel(console, window, cx),
            (PanelKind::Changes, false) => area.remove_panel(changes, window, cx),
            (PanelKind::Folders, true) => area.add_panel_view(panel_handle(folders), DockPlacement::Left, None, window, cx),
            (PanelKind::Treemap, true) => area.add_panel_view(panel_handle(treemap), DockPlacement::Right, None, window, cx),
            (PanelKind::Details, true) => area.add_panel_view(panel_handle(details), DockPlacement::Right, None, window, cx),
            (PanelKind::Preview, true) => area.add_panel_view(panel_handle(preview), DockPlacement::Right, None, window, cx),
            (PanelKind::Console, true) => area.add_panel_view(panel_handle(console), DockPlacement::Bottom, None, window, cx),
            (PanelKind::Changes, true) => area.add_panel_view(panel_handle(changes), DockPlacement::Bottom, None, window, cx),
        });
        if kind == PanelKind::Changes {
            self.changes_counting(open, cx);
        }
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

    /// The Changes panel counts while it is open (and the folder tree's
    /// menu says so).
    pub(super) fn changes_counting(&mut self, open: bool, cx: &mut Context<Self>) {
        self.changes.update(cx, |panel, cx| panel.set_open(open, cx));
        self.folders.update(cx, |folders, cx| folders.set_changes_panel(open, cx));
    }

    /// The own filter of the changes switched on (the Changes panel opened
    /// at its chips) or off.
    pub(super) fn own_change_filter(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.changes.update(cx, |panel, cx| panel.set_own_filter(on, cx));
        if on {
            self.set_panel_open(PanelKind::Changes, true, window, cx);
            self.changes.update(cx, |panel, cx| panel.set_editing(true, cx));
        }
    }

    /// The activity changed: the folder tree shows the files changed last
    /// and how many changes a second.
    pub(super) fn activity_changed(&mut self, cx: &mut Context<Self>) {
        let (recent, rate) = {
            let activity = self.index.read(cx).activity().clone();
            let activity = platzwart_core::activity::Activity::lock(&activity);
            (activity.recent(crate::folder_tree::VISITS_SHOWN), activity.rate(std::time::Instant::now()))
        };
        self.folders.update(cx, |folders, cx| folders.set_activity(recent, rate, cx));
    }
}
