//! The Files panels of a window: which is active, opening and closing them, what each shows.

use super::*;

impl Platzwart {
    pub(super) fn view(&self) -> Option<&FileView> {
        self.views.get(self.active)
    }

    pub(super) fn table(&self) -> Option<&Entity<TableState<FileList>>> {
        self.view().map(|v| &v.table)
    }

    /// Open another Files panel next to the others; it becomes active.
    pub(super) fn new_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let table = cx.new(|cx| {
            let mut list = FileList::new();
            list.build_on_threads(cx);
            TableState::new(list, window, cx).row_selectable(false)
        });
        let panel = cx.new(|cx| FilesPanel::new(table.clone(), cx));
        let weak = cx.entity().downgrade();
        let panel_id = panel.entity_id();
        table.update(cx, |t, _| {
            let list = t.delegate_mut();
            list.set_handlers(self.on_command.clone(), self.on_drop.clone());
            let (weak, named) = (weak.clone(), weak.clone());
            list.set_rename_handler(Rc::new(move |node, name, window, cx| {
                weak.update(cx, |this, cx| this.finish_rename(node, &name, window, cx)).ok();
            }));
            list.set_new_named_handler(Rc::new(move |node, name, window, cx| {
                named.update(cx, |this, cx| this.finish_new(node, name, window, cx)).ok();
            }));
            list.set_icons(self.icons.clone());
        });
        panel.update(cx, |p, _| {
            p.set_thumbs(self.thumbs.clone());
            p.set_command_handler(self.on_command.clone());
            p.set_drop_handler(self.on_drop.clone());
        });
        panels::register(
            panel_id,
            PanelFrame {
                title: tr!("Files"),
                roams: false,
                on_close: Rc::new(move |window, cx| {
                    weak.update(cx, |this, cx| this.close_view(panel_id, window, cx)).ok();
                }),
            },
        );
        if let Some(tree) = self.tree.clone() {
            let drives = self.drives.clone();
            table.update(cx, |t, cx| {
                t.delegate_mut().set_tree(tree.clone());
                t.refresh(cx);
            });
            panel.update(cx, |p, cx| p.set_tree(tree, drives, cx));
        }
        self._subscriptions.push(cx.subscribe_in(&panel, window, move |this, panel, event: &FilesEvent, window, cx| {
            if let Some(ix) = this.views.iter().position(|v| &v.panel == panel) {
                this.activate_view(ix, cx);
            }
            match event {
                FilesEvent::Fullscreen => this.preview_fullscreen(window, cx),
                FilesEvent::Marked(error) => this.marks_changed(error.clone(), cx),
                FilesEvent::Activated => {}
            }
        }));
        self._subscriptions.push(cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
            if let TableEvent::ColumnWidthsChanged(widths) = event {
                table.update(cx, |t, _| t.delegate_mut().remember_widths(widths));
            }
        }));
        self._subscriptions.push(cx.observe(&table, |this, table, cx| {
            if this.table() == Some(&table) {
                this.update_details(cx);
            }
            cx.notify();
        }));
        self.dock.update(cx, |area, cx| {
            area.add_panel_view(panel_handle(panel.clone()), DockPlacement::Center, None, window, cx)
        });
        self.views.push(FileView { panel, table, place: Place::Own });
        self.active = self.views.len() - 1;
        self.views.len() - 1
    }

    pub(super) fn activate_view(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.views.len() {
            return;
        }
        self.active = ix;
        if let ListMode::Folder(folder) = self.views[ix].table.read(cx).delegate().mode() {
            let folder = *folder;
            // The tree shows its folder where it showed it for this panel
            // (below a Quick access entry, say).
            let place = self.views[ix].place.clone();
            if folder != self.current || place != self.place {
                self.current = folder;
                self.folders.update(cx, |f, cx| f.reveal_in(folder, &place, cx));
                self.place = self.folders.read(cx).place();
                self.views[ix].place = self.place.clone();
                self.treemap.update(cx, |t, cx| t.show(folder, cx));
            }
        }
        self.update_details(cx);
        cx.notify();
    }

    pub(super) fn close_view(&mut self, panel_id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.views.iter().position(|v| v.panel.entity_id() == panel_id) else { return };
        let view = self.views.remove(ix);
        panels::unregister(panel_id);
        self.dock.update(cx, |area, cx| area.remove_panel(view.panel, window, cx));
        self.tidy_docks(window, cx);
        self.active = self.active.min(self.views.len().saturating_sub(1));
        cx.notify();
    }

    /// The view a navigation goes to: the active one unless it is pinned,
    /// else another unpinned one, else a new one.
    pub(super) fn navigation_target(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let pinned = |v: &FileView, cx: &App| v.panel.read(cx).pinned;
        if let Some(view) = self.views.get(self.active)
            && !pinned(view, cx)
        {
            return self.active;
        }
        match self.views.iter().position(|v| !pinned(v, cx)) {
            Some(ix) => {
                self.active = ix;
                ix
            }
            None => self.new_view(window, cx),
        }
    }

    /// Files were marked on a list (in a list or the preview): every list
    /// and the preview show it; a list that could not be written says so.
    pub(super) fn marks_changed(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        if let Some(error) = error {
            self.message = Some(error.into());
        }
        // Lists searched for or left out: that follows.
        let lists_in_use =
            !self.exclusion_editor.read(cx).lists().is_empty() || !self.search_bar.read(cx).lists().is_empty();
        if lists_in_use {
            self.refresh_filters(cx);
        }
        for view in &self.views {
            view.table.update(cx, |_, cx| cx.notify());
            view.panel.update(cx, |_, cx| cx.notify());
        }
        for preview in self.previews() {
            preview.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// [Space] in a list (or [F] in the details): its file in the preview, over the whole window.
    /// It goes to the preview the files selected go to (with none open and
    /// unpinned, the Preview panel opens; with all pinned, the first shows
    /// what it keeps).
    pub(super) fn preview_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview_target(cx).is_none() {
            self.set_panel_open(PanelKind::Preview, true, window, cx);
        }
        self.update_details(cx);
        let preview = self.preview_target(cx).unwrap_or_else(|| self.preview.clone());
        preview.update(cx, |p, cx| p.set_fullscreen(true, window, cx));
    }

    /// A file chosen in the Changes panel: into the preview and the details,
    /// until the list's selection changes.
    pub(super) fn choose_changed(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        self.changes_chosen = Some((path, selection));
        self.update_details(cx);
    }

    pub(super) fn update_details(&mut self, cx: &mut Context<Self>) {
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        match self.changes_chosen.clone() {
            Some((path, listed)) if listed == selection => return self.show_chosen(&path, cx),
            Some(_) => self.changes_chosen = None,
            None => {}
        }
        let current = self.current;
        // The preview shows the file under the cursor (or the first selected).
        let (path, is_dir, ahead) = match (&self.tree, self.table()) {
            (Some(tree), Some(table)) => {
                let list = table.read(cx).delegate();
                let node = list.cursor().filter(|n| selection.contains(n)).or_else(|| selection.first().copied());
                let tree = tree.borrow();
                // Arrowing on, the next files come into view (or the ones before).
                let ahead: Vec<PathBuf> = node
                    .and_then(|n| list.entries().iter().position(|&e| e == n))
                    .map(|at| {
                        let entries = list.entries();
                        let next = entries.iter().skip(at + 1).take(3);
                        let before = entries[..at].iter().rev().take(2);
                        next.chain(before).map(|&e| tree.path(e)).collect()
                    })
                    .unwrap_or_default();
                (node.map(|n| tree.path(n)), node.is_some_and(|n| tree.node(n).is_dir()), ahead)
            }
            _ => (None, false, Vec::new()),
        };
        self.details.update(cx, |d, cx| d.show(selection, current, cx));
        // Into the unpinned preview clicked last (none if all are pinned).
        if let Some(preview) = self.preview_target(cx) {
            preview.update(cx, |p, cx| {
                p.show(path, is_dir, cx);
                p.set_ahead(ahead, cx);
            });
        }
    }

    /// The file chosen among the changes in the preview, and in the details
    /// where the tree knows it.
    fn show_chosen(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let found = self.tree.as_ref().and_then(|tree| {
            let tree = tree.borrow();
            tree.find_path(path).map(|node| (node, tree.node(node).parent))
        });
        if let Some((node, folder)) = found {
            self.details.update(cx, |d, cx| d.show(vec![node], folder, cx));
        }
        if let Some(preview) = self.preview_target(cx) {
            preview.update(cx, |p, cx| {
                p.show(Some(path.to_path_buf()), false, cx);
                p.set_ahead(Vec::new(), cx);
            });
        }
    }
}
