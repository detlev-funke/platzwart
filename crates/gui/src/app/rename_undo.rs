//! Rename many (the rename panel's results) and Undo.

use super::*;

impl Platzwart {
    /// What the rename panel works on: `targets`, or with nothing selected the
    /// entries the active list shows; while searching, a selected folder
    /// stands for the matches in it.
    pub(super) fn rename_paths(&self, targets: &[NodeId], cx: &App) -> Vec<PathBuf> {
        let Some(tree) = self.tree.clone() else { return Vec::new() };
        let shown: Vec<NodeId>;
        let targets = if targets.is_empty() {
            shown = self.table().map(|t| t.read(cx).delegate().entries().to_vec()).unwrap_or_default();
            &shown[..]
        } else {
            targets
        };
        {
            let tree = tree.borrow();
            // While searching, a selected folder stands for the matches in it:
            // those are renamed (flat), not the folder.
            let targets: Vec<NodeId> = match &self.search {
                Some(active) => {
                    let hits: std::collections::HashSet<NodeId> = active.hits.iter().copied().collect();
                    let mut expanded = Vec::new();
                    let mut folders = std::collections::HashSet::new();
                    for &target in targets {
                        if hits.contains(&target) || !tree.node(target).is_dir() {
                            expanded.push(target);
                        } else {
                            folders.insert(target);
                        }
                    }
                    // Each match's way up looked at once – not once for
                    // each folder (the panel follows every few tenths of a
                    // second while the matches come).
                    if !folders.is_empty() {
                        expanded.extend(active.hits.iter().copied().filter(|&h| tree.ancestors_and_self(h).skip(1).any(|a| folders.contains(&a))));
                    }
                    expanded.sort_unstable();
                    expanded.dedup();
                    expanded
                }
                None => targets.to_vec(),
            };
            targets.iter().filter(|&&n| tree.node(n).parent != tree.root()).map(|&n| tree.path(n)).collect()
        }
    }

    /// Opens the rename panel (docked at the bottom) for `targets` (see
    /// `rename_paths`).
    pub(super) fn open_rename_panel(&mut self, targets: &[NodeId], window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.rename_paths(targets, cx);
        self.rename_sync = self.rename_fingerprint(cx);
        let panel = self.rename.clone();
        let docked = self.dock.read(cx).panel(PanelId::from(panel.entity_id())).is_some();
        if !docked {
            self.dock.update(cx, |area, cx| {
                if area.has_dock(DockPlacement::Bottom) {
                    area.add_panel_view(panel_handle(panel.clone()), DockPlacement::Bottom, None, window, cx);
                } else {
                    area.set_dock(DockPlacement::Bottom, DockLayout::tabs().panel_view(panel_handle(panel.clone()), cx), window, cx);
                    area.set_dock_size(DockPlacement::Bottom, px(300.), window, cx);
                }
            });
            self.tidy_docks(window, cx);
        }
        panel.update(cx, |p, cx| p.set_entries(paths, window, cx));
        cx.notify();
    }

    /// A cheap fingerprint of what the rename panel would take now, to
    /// follow changes without recomputing every tick.
    pub(super) fn rename_fingerprint(&self, cx: &App) -> Option<RenameFingerprint> {
        let list = self.table()?.read(cx).delegate();
        let selection = list.selection();
        let entries = list.entries();
        let hits = self.search.as_ref().map_or(0, |s| s.hits.len());
        Some((selection.len(), entries.len(), selection.first().copied(), entries.first().copied(), self.current, hits))
    }

    /// Explorer's menu for the selection and the folder shown is read ahead,
    /// so a context menu need not wait for it.
    pub(super) fn prepare_explorer_menu(&mut self, cx: &mut Context<Self>) {
        if !explorer_menu::SUPPORTED {
            return;
        }
        let Some(tree) = self.tree.clone() else { return };
        let selection: Vec<NodeId> = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        let key = (selection, self.current);
        if self.explorer_prepared.as_ref() == Some(&key) {
            return;
        }
        let (folder, paths) = {
            let tree = tree.borrow();
            let folder = (key.1 != tree.root()).then(|| tree.path(key.1));
            (folder, key.0.iter().take(500).map(|&n| tree.path(n)).collect::<Vec<_>>())
        };
        self.explorer_prepared = Some(key);
        if let Some(folder) = folder {
            explorer_menu::prepare(vec![folder], cx);
        }
        explorer_menu::prepare(paths, cx);
    }

    /// While the rename panel previews, it follows the selection and the list.
    pub(super) fn sync_rename_panel(&mut self, cx: &mut Context<Self>) {
        let panel = self.rename.clone();
        if self.dock.read(cx).panel(PanelId::from(panel.entity_id())).is_none() || !panel.read(cx).is_previewing() {
            return;
        }
        let fingerprint = self.rename_fingerprint(cx);
        if fingerprint == self.rename_sync {
            return;
        }
        self.rename_sync = fingerprint;
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        let paths = self.rename_paths(&selection, cx);
        panel.update(cx, |p, cx| p.follow_entries(paths, cx));
    }

    pub(super) fn close_rename_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.rename.clone();
        self.dock.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        self.tidy_docks(window, cx);
        cx.notify();
    }

    /// The rename panel renamed entries: remember it for undo, read the
    /// folders again.
    pub(super) fn renamed(&mut self, applied: platzwart_core::rename::Applied, cx: &mut Context<Self>) {
        let count = applied.moved.len();
        self.message = Some(match applied.errors.first() {
            None => trn!(count, "{n} item renamed", "{n} items renamed"),
            Some((path, err)) => tr!("Could not rename {path}: {error}", path = path.display(), error = err),
        }
        .into());
        // Renamed in place, the folders made or removed for it listed
        // again; the renamed entries come out selected.
        let more: Vec<PathBuf> = applied.created_dirs.iter().chain(&applied.removed_dirs).cloned().collect();
        let change = OwnChange::moved(&applied.moved, &more);
        if count > 0 {
            self.history.push(trn!(count, "Rename {n} item", "Rename {n} items"), undo::Entry::Moved(applied));
        }
        self.show_change(change, cx);
        cx.notify();
    }

    /// Whether typing goes into a text field (address, search, a dialog …):
    /// there Ctrl+Z belongs to the field.
    pub(super) fn text_field_focused(&self, window: &Window, cx: &App) -> bool {
        let in_lists = self.views.iter().any(|v| v.panel.focus_handle(cx).contains_focused(window, cx))
            || self.folders.focus_handle(cx).contains_focused(window, cx);
        // A name edited in place is a text field inside a list.
        let editing = self.views.iter().any(|v| v.table.read(cx).delegate().is_editing());
        editing || (window.focused(cx).is_some() && !in_lists)
    }

    /// Undoes the last file operation – on a thread: it puts back or takes
    /// away what was done, perhaps thousands of entries. One at a time.
    pub(super) fn undo_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.undoing {
            return;
        }
        let Some((label, entry)) = self.history.pop() else {
            self.message = Some(tr!("Nothing to undo").into());
            return cx.notify();
        };
        self.history.undoing = true;
        let work = cx.background_executor().spawn(async move {
            // What went and what came looked at on disk here, too.
            let reversed = undo::reverse(&entry).map(|mut reversed| {
                reversed.change = std::mem::take(&mut reversed.change).on_disk();
                reversed
            });
            (entry, reversed)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (entry, reversed) = work.await;
            this.update_in(cx, |this, window, cx| {
                this.history.undoing = false;
                this.undone(label, entry, reversed, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// An undo is done: shown, and what is left of it kept.
    fn undone(&mut self, label: String, entry: undo::Entry, reversed: Result<undo::Reversed, String>, window: &mut Window, cx: &mut Context<Self>) {
        match reversed {
            Ok(reversed) => {
                self.message = Some(tr!("Undone: {action}", action = label).into());
                self.show_change(reversed.change, cx);
                if let Some((left, error)) = reversed.left {
                    self.message = Some(tr!("Could not undo “{action}”: {error}", action = label, error = error).into());
                    self.history.push(label.clone(), left);
                }
                if !reversed.taken.is_empty() {
                    self.offer_numbered(reversed.taken, window, cx);
                }
                if !reversed.elsewhere.is_empty() {
                    self.move_back(label, reversed.elsewhere, cx);
                }
            }
            Err(err) => {
                self.message = Some(tr!("Could not undo “{action}”: {error}", action = label, error = err).into());
                // Kept, to try again.
                self.history.push(label, entry);
            }
        }
        cx.notify();
    }

    /// Entries to go back to another drive (where each is, where it was):
    /// moved by the shell, in the background – with its progress and its
    /// question should a name be taken, like the move there. What does not
    /// go back stays to be undone again.
    pub(super) fn move_back(&mut self, label: String, pairs: Vec<(PathBuf, PathBuf)>, cx: &mut Context<Self>) {
        use platzwart_shell::{FileOp, OpUi};
        let ui = if cfg!(test) { OpUi::Silent } else { OpUi::Explorer };
        // On the thread, looking on disk too: each one, before and after.
        let work = cx.background_executor().spawn(async move {
            // Only what is there: the shell does nothing at all if one is not.
            let there: Vec<(PathBuf, PathBuf)> = pairs.iter().filter(|(at, _)| std::fs::symlink_metadata(at).is_ok()).cloned().collect();
            let result = platzwart_shell::file_operation_each(FileOp::Move, &there, ui);
            // Gone: no longer where it was moved, and back where it was.
            let gone = |at: &PathBuf, to: &PathBuf| std::fs::symlink_metadata(at).is_err() && std::fs::symlink_metadata(to).is_ok();
            let (back, left): (Vec<_>, Vec<_>) = pairs.into_iter().partition(|(at, to)| gone(at, to));
            (result, back, left)
        });
        cx.spawn(async move |this, cx| {
            let (result, back, left) = work.await;
            this.update(cx, |this, cx| {
                this.show_change(OwnChange::moved(&back, &[]), cx);
                if !left.is_empty() {
                    let error = match result {
                        Err(err) => err.to_string(),
                        Ok(_) => tr!("Operation cancelled").to_string(),
                    };
                    this.message = Some(tr!("Could not undo “{action}”: {error}", action = label, error = error).into());
                    this.history.push(label, undo::moved(left.into_iter().map(|(at, to)| (to, at)).collect()));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Entries that could not go back, their old name taken by something
    /// new (nothing was replaced): listed, with the offer to put each there
    /// anyway under a free name with a number (`name (2).txt`).
    pub(super) fn offer_numbered(&mut self, taken: Vec<(PathBuf, PathBuf)>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let rows: Vec<(String, String)> = taken
            .iter()
            .map(|(_, wanted)| {
                let name = wanted.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                (name, wanted.parent().map(|p| p.display().to_string()).unwrap_or_default())
            })
            .collect();
        let place = move |window: &mut Window, cx: &mut App| {
            // On a thread: it moves them, looking for free names on disk.
            let (taken, weak) = (taken.clone(), weak.clone());
            let work = cx.background_executor().spawn(async move { platzwart_core::rename::place_numbered(&taken) });
            cx.spawn(async move |cx| {
                let placed = work.await;
                weak.update(cx, |this, cx| {
                    this.show_change(OwnChange::moved(&placed, &[]), cx);
                    this.message = Some(trn!(placed.len(), "{n} entry placed with a number", "{n} entries placed with a number").into());
                    cx.notify();
                })
                .ok();
            })
            .detach();
            window.close_dialog(cx);
        };
        let choices = Choices::new(vec![Choice::cancel(tr!("Leave them")), Choice::new(tr!("Place with a number"), Kind::Plain, place)], 1, cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            let muted = cx.theme().muted_foreground;
            dialog
                .title(tr!("Names taken"))
                .w(px(520.))
                .child(
                    v_flex()
                        .gap_2()
                        .text_sm()
                        .child(tr!("These entries could not go back: their old name is taken by something new. Nothing was replaced."))
                        .children(rows.iter().map(|(name, folder)| {
                            h_flex().gap_2().child(div().child(name.clone())).child(div().text_xs().text_color(muted).child(folder.clone()))
                        })),
                )
                .choices(&choices, window, cx)
        });
    }

    pub(super) fn finish_rename(&mut self, node: NodeId, new_name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let path = tree.borrow().path(node);
        if path.file_name().is_some_and(|n| n == new_name) {
            return;
        }
        // On a thread (perhaps on the network), then in the tree.
        let name = new_name.trim().to_string();
        let work = cx.background_executor().spawn({
            let (path, name) = (path.clone(), name.clone());
            async move { shell::rename(&path, &name) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let renamed = work.await;
            this.update_in(cx, |this, window, cx| {
                match renamed {
                    Ok(_) => {
                        let new_path = path.with_file_name(&name);
                        this.history.push(tr!("Rename").to_string(), undo::moved(vec![(path.clone(), new_path)]));
                        let node = this.rename_in_tree(&path, &name).unwrap_or(node);
                        this.message = Some(tr!("Renamed to “{name}”", name = name).into());
                        this.pull_tree_changes(cx);
                        if node == this.current {
                            this.set_address(node, window, cx);
                        }
                    }
                    Err(err) => this.message = Some(tr!("Could not rename: {error}", error = err).into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
