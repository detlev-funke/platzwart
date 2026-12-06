//! Scanning: adopting the index, following its progress and the changes the watcher reports.

use super::*;

impl Platzwart {
    /// Reads all drives anew – for every window.
    pub(super) fn start_scan(&mut self, cx: &mut Context<Self>) {
        self.index.update(cx, |index, cx| index.start_scan(cx));
    }

    /// Gives the tree of the index to all views – at the start, and when
    /// all drives were read anew. Nothing to do if they have it already.
    pub(super) fn adopt_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.index.read(cx);
        let tree = index.tree(self.lens);
        if self.tree.as_ref().is_some_and(|t| t.key() == tree.key()) {
            return;
        }
        self.drives = index.drives().to_vec();
        // A new tree: what was left out one by one (by the old one's nodes) is found anew.
        let by_name = self.exclusions.as_deref().map(|e| Exclusions { nodes: Default::default(), ..e.clone() });
        tree.set_exclusions(by_name.as_ref());

        self.search = None;
        self.message = None;
        self.last_version = 0;
        self.tree = Some(tree.clone());
        // What Esc put aside keeps its words, not the old tree's folders.
        if let Some(parked) = &mut self.parked {
            parked.scope = None;
            parked.details = None;
        }
        // Nodes of the old tree mean nothing in the new one.
        self.current = 0;
        self.back.clear();
        self.forward.clear();
        self.open_soon = None;

        self.folders.update(cx, |f, cx| f.set_tree(tree.clone(), cx));
        for view in &self.views {
            let drives = self.drives.clone();
            view.table.update(cx, |t, cx| {
                t.delegate_mut().set_tree(tree.clone());
                t.refresh(cx);
            });
            view.panel.update(cx, |p, cx| p.set_tree(tree.clone(), drives, cx));
        }
        self.treemap.update(cx, |t, cx| t.set_tree(tree.clone(), cx));
        self.clipboard.update(cx, |c, cx| c.set_tree(tree.clone(), cx));
        let icons = self.icons.clone();
        self.details.update(cx, |d, cx| d.set_tree(tree, icons, cx));
        self.set_address(0, window, cx);
        cx.notify();
    }

    /// `tree` instead of the drives, for every window.
    #[cfg(test)]
    pub(super) fn use_tree(&mut self, tree: platzwart_core::FsTree, window: &mut Window, cx: &mut Context<Self>) {
        self.index.update(cx, |index, cx| index.replace(tree, cx));
        self.adopt_tree(window, cx);
    }

    pub(super) fn cancel_scan(&mut self, cx: &mut Context<Self>) {
        self.index.update(cx, |index, _| index.cancel_scan());
        cx.notify();
    }

    pub(super) fn rescan(&mut self, dirs: &[NodeId], cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        self.index.update(cx, |index, _| index.rescan(&tree, dirs));
        self.pull_tree_changes(cx);
    }

    /// Follows changes made outside the app in the folders the lists show: a
    /// changed file gets its new size at once, a removed one goes; for new or
    /// renamed entries the folder's own entries are read again half a second
    /// after it calmed down.
    pub(super) fn follow_changes(&mut self, tree: &SharedTree, cx: &mut Context<Self>) {
        let dirs: Vec<(PathBuf, bool)> = {
            let tree = tree.borrow();
            self.views
                .iter()
                .enumerate()
                .filter_map(|(ix, view)| match view.table.read(cx).delegate().mode() {
                    ListMode::Folder(id) if *id != tree.root() => Some((tree.path(*id), false)),
                    // Flat as well: only the folder itself (a whole subtree, say
                    // C:\, never rests).
                    ListMode::Flat(_) if ix == self.active && self.current != tree.root() => Some((tree.path(self.current), false)),
                    _ => None,
                })
                // Not the network: watching asks it on this thread, again and
                // again while it does not answer (F5 reads it again).
                .filter(|(dir, _)| !in_network(dir, &self.drives))
                .collect()
        };
        let Some(watcher) = self.watcher.as_mut() else { return };
        watcher.set(&dirs);
        // A burst of changes is taken a slice per tick, the rest next time.
        let changes = watcher.changes(MAX_CHANGES_PER_TICK);
        let now = std::time::Instant::now();
        let parent = |p: &std::path::Path| p.parent().map(std::path::Path::to_path_buf);
        for change in changes {
            match change {
                Change::Modified(path) => {
                    let node = tree.whole().find_path(&path);
                    match (node, std::fs::metadata(&path)) {
                        (Some(node), Ok(meta)) if meta.is_file() => {
                            let modified = meta
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map_or(0, |d| d.as_secs() as i64);
                            tree.borrow_mut().update_file(node, meta.len(), modified);
                        }
                        // Not known yet: the folder gets read again.
                        (None, Ok(_)) => {
                            if let Some(dir) = parent(&path) {
                                self.refresh_due.insert(dir, now);
                            }
                        }
                        _ => {}
                    }
                }
                Change::Removed(path) => {
                    // Saving often replaces a file; only what is really gone goes.
                    if !path.exists() {
                        let node = tree.whole().find_path(&path);
                        if let Some(node) = node {
                            tree.borrow_mut().remove(node);
                        }
                    }
                }
                Change::Created(path) => {
                    if let Some(dir) = parent(&path) {
                        self.refresh_due.insert(dir, now);
                    }
                }
                Change::Unknown(dir) => {
                    self.refresh_due.insert(dir, now);
                }
            }
        }
        let calm = std::time::Duration::from_millis(500);
        let due: Vec<PathBuf> = self.refresh_due.iter().filter(|(_, at)| at.elapsed() >= calm).map(|(dir, _)| dir.clone()).collect();
        let mut nodes = Vec::new();
        for dir in due {
            self.refresh_due.remove(&dir);
            if let Some(node) = tree.whole().find_path(&dir) {
                nodes.push(node);
            }
        }
        // Only these folders' own entries: what lies below known folders
        // stays, so it works for folders of any size and while the scan
        // still runs.
        if !nodes.is_empty() {
            self.index.update(cx, |index, _| index.relist(tree, &nodes));
        }
        // The folder shown moved along when the one above it was listed
        // again (in this window or another).
        if let Some(moved) = tree.whole().moved(self.current) {
            self.current = moved;
        }
    }

    /// Pull scan results and search hits into the views (every TICK; also
    /// called to show a change at once).
    pub(super) fn tick(&mut self, cx: &mut Context<Self>) {
        self.save_layout(cx);
        self.sync_rename_panel(cx);
        self.prepare_explorer_menu(cx);
        let Some(tree) = self.tree.clone() else { return };
        self.follow_changes(&tree, cx);
        // The index puts what its scans find into the tree (see `Index`).
        let mut busy = !self.archive_jobs.is_empty() || self.index.read(cx).busy();
        self.arrive(&tree, cx);

        let mut hits_changed = false;
        let mut finished_contents = None;
        if let Some(active) = &mut self.search
            && let Some(contents) = &mut active.contents
        {
            busy = true;
            let before = active.hits.len();
            let finished = contents.drain(&mut active.hits);
            hits_changed = active.hits.len() != before;
            if finished {
                let (searched, _) = contents.progress();
                finished_contents = Some((contents.from_memory(), searched));
                active.summary = trn!(
                    active.hits.len(),
                    "{n} match in {files} files searched",
                    "{n} matches in {files} files searched",
                    files = format::count(searched)
                );
                active.contents = None;
            }
        }
        if finished_contents.is_some() {
            self.last_content_search = finished_contents;
        }
        if hits_changed {
            self.apply_search_filter(cx);
        }

        if let Some(path) = self.start_path.clone()
            && let Some(node) = tree.borrow().find_path(&path)
        {
            self.start_path = None;
            // Found in the network: no more "looking for".
            if self.message.as_ref() == Some(&looking_for(&path)) {
                self.message = None;
            }
            self.open_soon = Some(node);
            cx.notify();
        }
        // The flat list follows a growing tree – at most every second and a
        // half, and never more often than ten times its own building time.
        let structure = tree.borrow().structure_version();
        if self.flat
            && self.search.is_none()
            && self.flat_built.as_ref().is_some_and(|built| {
                built.structure != structure && built.at.elapsed() > Duration::from_millis(1500).max(built.cost * 10)
            })
        {
            self.refresh_list(self.active, cx);
        }
        // The folder tree says whether the network is being searched – also
        // when the search found no computer at all.
        let search = Index::network_search(cx);
        if search != self.network_search {
            self.network_search = search;
            self.folders.update(cx, |f, cx| f.refresh(cx));
        }
        busy |= self.pull_tree_changes(cx);
        // After the lists took them in: selected where they are shown – all
        // at once, or after a while those that came.
        if let Some((paths, since)) = &self.pending_select {
            let found: Vec<Option<NodeId>> = {
                let tree = tree.whole();
                paths.iter().map(|path| tree.find_path(path)).collect()
            };
            if found.iter().all(Option::is_some) || since.elapsed() > SELECT_WAIT {
                self.pending_select = None;
                self.select_in_list_all(&found.into_iter().flatten().collect::<Vec<_>>(), cx);
            }
        }
        if busy {
            cx.notify();
        }
    }

    /// After an own change on disk (see [`OwnChange`]): what changed comes
    /// into the lists without the rest being read again. Entries renamed
    /// in their folder take the new name, those that went leave the tree,
    /// the folders whose entries changed are only listed again – the rows
    /// that were there stay, nothing flickers –, folders something went
    /// into are read again whole, and what came is selected once it is
    /// there. (F5 still reads a folder anew.)
    pub(super) fn show_change(&mut self, change: OwnChange, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        // All looked up before any is renamed (a ↔ b).
        let renamed: Vec<(NodeId, String)> = {
            let whole = tree.whole();
            change.renamed.iter().filter_map(|(from, to)| Some((whole.find_path(from)?, to.file_name()?.to_string_lossy().into_owned()))).collect()
        };
        for (node, name) in renamed {
            tree.borrow_mut().rename(node, &name);
        }
        for path in change.gone.iter().filter(|path| std::fs::symlink_metadata(path).is_err()) {
            let node = tree.whole().find_path(path);
            if let Some(node) = node {
                tree.borrow_mut().remove(node);
            }
        }
        let (dirs, into): (Vec<NodeId>, Vec<NodeId>) = {
            let whole = tree.whole();
            // A folder not in the tree (made just now): the one above it,
            // which reads it whole as something new.
            let mut dirs: Vec<NodeId> = change.dirs.iter().filter_map(|d| d.ancestors().find_map(|a| whole.find_path(a))).collect();
            dirs.sort_unstable();
            dirs.dedup();
            (dirs, change.into.iter().filter_map(|path| whole.find_path(path)).collect())
        };
        // The folders gone into first: when the folder above is listed with
        // something new, they move to new rows, and their listing to come
        // goes along.
        self.index.update(cx, |index, _| {
            index.rescan(&tree, &into);
            index.relist(&tree, &dirs);
        });
        let select: Vec<PathBuf> = change.select.into_iter().filter(|path| std::fs::symlink_metadata(path).is_ok()).collect();
        self.pending_select = (!select.is_empty()).then(|| (select, std::time::Instant::now()));
        self.pull_tree_changes(cx);
    }

    /// Shows what changed in the index's tree since the last look: entries
    /// that came or went rebuild the lists (a flat one at its own pace, see
    /// `tick`) and the folder tree; sizes alone only draw again. Whether
    /// anything changed. Called by `tick`, and at once after an own change
    /// (a rescan, a rename, exclusions).
    pub(super) fn pull_tree_changes(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tree) = self.tree.clone() else { return false };
        let version = tree.borrow().version();
        if version == self.last_version {
            return false;
        }
        self.last_version = version;
        let structure = tree.borrow().structure_version();
        let rebuild = structure != self.last_structure;
        self.last_structure = structure;
        if rebuild {
            self.folders.update(cx, |f, cx| f.refresh(cx));
        }
        for view in &self.views {
            view.table.update(cx, |t, cx| {
                if rebuild && !matches!(t.delegate().mode(), ListMode::Flat(_)) {
                    t.delegate_mut().rebuild();
                }
                cx.notify();
            });
        }
        self.treemap.update(cx, |_, cx| cx.notify());
        self.update_details(cx);
        cx.notify();
        true
    }
}
