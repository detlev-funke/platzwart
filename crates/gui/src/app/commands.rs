//! Commands on the selection: open, copy, move, delete, the clipboard, drag and drop.

use super::*;

impl Platzwart {
    /// The entries a command on `node` applies to: the active list's
    /// selection if `node` is part of it, else just `node`.
    pub(super) fn targets(&self, node: NodeId, cx: &App) -> Vec<NodeId> {
        let selection = self.table().map(|t| t.read(cx).delegate().selection()).unwrap_or_default();
        if selection.contains(&node) { selection } else { vec![node] }
    }

    pub(super) fn run_command(&mut self, command: Command, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let path = tree.borrow().path(node);
        let targets = self.targets(node, cx);
        let paths: Vec<PathBuf> = targets.iter().map(|&n| tree.borrow().path(n)).collect();
        match command {
            Command::Open => self.activate(node, window, cx),
            Command::Up => self.go_up(window, cx),
            Command::OpenWith => shell::open_with(&path),
            Command::Reveal => shell::reveal(&path, cx),
            Command::Decrypt => self.decrypt(path.clone(), window, cx),
            Command::OpenConsole | Command::OpenTerminal => {
                // A file: the folder it is in.
                let dir = if tree.borrow().node(node).is_dir() { path.clone() } else { path.parent().map(PathBuf::from).unwrap_or_default() };
                if command == Command::OpenConsole {
                    self.set_panel_open(PanelKind::Console, true, window, cx);
                    self.console.update(cx, |c, cx| c.open_at(dir, window, cx));
                } else if let Err(err) = console_panel::open_external(&dir) {
                    self.message = Some(tr!("No terminal could be opened: {error}", error = err).into());
                }
            }
            Command::CopyPath => {
                let text: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n")));
                self.message = Some(trn!(paths.len(), "{n} path copied", "{n} paths copied").into());
            }
            Command::Properties => shell::properties(&path),
            Command::RunProgram(ix) => {
                if let Some(program) = crate::menu_custom::program(ix)
                    && let Err(err) = shell::start_program(&program.path, &paths)
                {
                    self.message = Some(tr!("“{name}” could not be started: {error}", name = program.label, error = err).into());
                }
            }
            Command::Rename if targets.len() > 1 => self.open_rename_panel(&targets, window, cx),
            Command::Rename => {
                if !self.start_inline_rename(node, false, window, cx) {
                    self.open_rename_dialog(node, window, cx);
                }
            }
            Command::Pin => self.folders.update(cx, |f, cx| f.pin(&path, cx)),
            Command::Rescan => self.rescan(&[node], cx),
            // Shift+Del – or Shift with a click on "Delete" – deletes for good.
            Command::Trash | Command::Delete => {
                let erase = command == Command::Delete || window.modifiers().shift;
                self.ask_delete(&targets, erase, window, cx);
            }
            Command::Copy | Command::Cut => self.copy_to_clipboard(&targets, &paths, command == Command::Cut, cx),
            Command::Paste | Command::MoveHere => {
                // Moving (⌥⌘V): what was copied elsewhere too, as the Finder's
                // "Move Item Here".
                let moving = command == Command::MoveHere;
                // Into the folder itself, or into the folder a file sits in.
                let dest = if tree.borrow().node(node).is_dir() { node } else { tree.borrow().node(node).parent };
                // Copied in a remote panel: downloaded here.
                let dest_path = tree.borrow().path(dest);
                if !moving && crate::remote_panel::paste_remote(dest_path.clone(), cx) {
                    return cx.notify();
                }
                match platzwart_shell::files_from_clipboard() {
                    Some(files) => {
                        let cut = files.cut || moving;
                        let op = if cut { FileOp::Move } else { FileOp::Copy };
                        // Copied while something was hidden: only what was shown.
                        let shown = self.clip.as_ref().filter(|clip| clip.is_on(&files.paths)).map(|clip| clip.pairs(&dest_path));
                        self.transfer(op, files.paths, shown, dest, cut, cx);
                    }
                    // Files not on a drive yet: copied on another computer
                    // (remote desktop, virtual machine), from a mail …
                    None if !moving && platzwart_shell::can_paste_from_clipboard() => self.paste_from_elsewhere(dest, cx),
                    None => self.message = Some(tr!("No files on the clipboard").into()),
                }
            }
            Command::Archive => self.open_archive_dialog(&targets, window, cx),
            Command::Extract { into_folder } => self.extract_archives(&targets, into_folder, window, cx),
            Command::TestArchives => self.test_archives(&targets, window, cx),
            Command::New(kind) => {
                let folder = if tree.borrow().node(node).is_dir() { node } else { tree.borrow().node(node).parent };
                self.new_entry_in(kind, folder, window, cx);
            }
        }
        cx.notify();
    }

    /// Puts `paths` (of `targets`) on the clipboard, to be copied or (`cut`)
    /// moved. While exclusions or a search hide something in them, notes
    /// what is shown: a paste in Platzwart takes only that along.
    pub(super) fn copy_to_clipboard(&mut self, targets: &[NodeId], paths: &[PathBuf], cut: bool, cx: &mut Context<Self>) {
        use crate::clip_plan::Noted;
        let Some(tree) = self.tree.clone() else { return };
        let hits: Option<std::collections::HashSet<NodeId>> = self.search.as_ref().map(|s| s.hits.iter().copied().collect());
        let filtering = self.exclusions.is_some() || hits.is_some();
        let noted = crate::clip_plan::note(&tree.borrow(), targets, hits.as_ref(), filtering);
        let clip = match noted {
            Noted::Nothing => {
                self.message = Some(tr!("Nothing shown to copy – what is in it is hidden.").into());
                return;
            }
            Noted::Unread => {
                self.message = Some(tr!("Not every folder is read completely yet – copy again in a moment.").into());
                return;
            }
            Noted::All => None,
            Noted::Shown(clip) => Some(clip),
        };
        let n = paths.len();
        let mut message = match platzwart_shell::copy_files_to_clipboard(paths, cut) {
            Ok(()) if cut => trn!(n, "{n} item cut – paste with Ctrl+V", "{n} items cut – paste with Ctrl+V"),
            Ok(()) => trn!(n, "{n} item copied – paste with Ctrl+V", "{n} items copied – paste with Ctrl+V"),
            Err(err) => {
                self.message = Some(tr!("Clipboard: {error}", error = err).into());
                return;
            }
        };
        if let Some(clip) = &clip {
            let size = platzwart_core::format::bytes(clip.kept_bytes);
            message.push(' ');
            message.push_str(&if cut {
                trn!(clip.kept_files, "Only what is shown goes along: {n} hidden file ({size}) stays.", "Only what is shown goes along: {n} hidden files ({size}) stay.", size = size)
            } else {
                trn!(clip.kept_files, "Only what is shown goes along: {n} hidden file ({size}) is left out.", "Only what is shown goes along: {n} hidden files ({size}) are left out.", size = size)
            });
        }
        self.clipboard.update(cx, |c, cx| c.set_note(clip.clone(), cx));
        self.clip = clip;
        self.message = Some(message.into());
    }

    /// Copy or move `sources` into `dest` with Explorer's own progress and
    /// conflict dialogs, then show what landed, selected (see
    /// `show_change`). `shown`: of
    /// the sources only these entries, each to its own new path (see
    /// `clip_plan`).
    pub(super) fn transfer(
        &mut self,
        op: FileOp,
        sources: Vec<PathBuf>,
        shown: Option<Vec<(PathBuf, PathBuf)>>,
        dest: NodeId,
        clear_clipboard: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.tree.clone() else { return };
        if sources.is_empty() || shown.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        let dest_path = tree.borrow().path(dest);
        // The names that go into `dest` (a folder of such a name that is
        // there already gets merged), and for a move what leaves its place.
        let names: Vec<std::ffi::OsString> = match &shown {
            Some(pairs) => pairs
                .iter()
                .filter_map(|(_, to)| Some(to.strip_prefix(&dest_path).ok()?.components().next()?.as_os_str().to_owned()))
                .collect(),
            None => sources.iter().filter_map(|s| s.file_name().map(std::ffi::OsStr::to_owned)).collect(),
        };
        let gone: Vec<PathBuf> = match (&shown, op) {
            (_, FileOp::Copy) => Vec::new(),
            (Some(pairs), _) => pairs.iter().map(|(source, _)| source.clone()).collect(),
            (None, _) => sources.clone(),
        };
        let count = sources.len();
        let dest_name = dest_path.display().to_string();
        // On Windows Explorer's window shows how far it is and has the
        // buttons; elsewhere they are in the status bar.
        let control = Arc::new(platzwart_shell::Control::new());
        let steer = (!cfg!(windows)).then(|| Steer::Files(control.clone()));

        // What undo may take back, decided before anything happens: only
        // what lands where nothing was. A name taken already (Explorer asks,
        // replaces or picks another name) is left out, so undo never touches
        // what was there before. Moves: the pairs whose target is free;
        // copies: what is new there, whole. Afterwards only what did land –
        // also when it was stopped part way.
        let results: Vec<(PathBuf, PathBuf)> = match &shown {
            Some(pairs) => pairs.clone(),
            None => sources.iter().filter_map(|s| Some((s.clone(), dest_path.join(s.file_name()?)))).collect(),
        };
        let only_shown = shown.is_some();
        let work = cx.background_executor().spawn({
            let dest_path = dest_path.clone();
            async move {
                // Looked at on disk here – each one, perhaps on the
                // network –, before anything happens.
                let results: Vec<(PathBuf, PathBuf)> = results.into_iter().filter(|(_, to)| std::fs::symlink_metadata(to).is_err()).collect();
                let copies = crate::clip_plan::copies(&sources, &dest_path);
                let before = crate::own_change::Entries::of(&dest_path);
                let result = match shown {
                    Some(pairs) => platzwart_shell::file_operation_each_with(op, &pairs, OpUi::Explorer, &control),
                    None => platzwart_shell::file_operation_with(op, &sources, &dest_path, OpUi::Explorer, &control),
                };
                let change = crate::own_change::OwnChange { gone, ..crate::own_change::since(&dest_path, &before, &names) }.on_disk();
                let (results, copies) = landed(results, copies);
                (result, change, results, copies)
            }
        });
        let id = self.new_job_id();
        let task = cx.spawn(async move |this, cx| {
            let (result, change, results, copies) = work.await;
            this.update(cx, |this, cx| {
                this.end_job(id);
                // What landed where nothing was can be undone – done, or
                // stopped part way.
                let undo = if op == FileOp::Move && !results.is_empty() {
                    this.history.push(trn!(count, "Move {n} item", "Move {n} items"), undo::moved(results));
                    true
                } else if op != FileOp::Move && !copies.is_empty() {
                    this.history.push(trn!(count, "Copy {n} item", "Copy {n} items"), undo::Entry::Copied(copies));
                    true
                } else {
                    false
                };
                this.message = Some(match result {
                    Ok(outcome) if outcome.aborted && undo => format!("{} · {}", tr!("Operation cancelled"), tr!("what arrived stays – Ctrl+Z takes it back")),
                    Ok(outcome) if outcome.aborted => tr!("Operation cancelled").to_string(),
                    Ok(_) => {
                        if clear_clipboard {
                            let _ = platzwart_shell::clear_file_clipboard();
                        }
                        let done = if op == FileOp::Move {
                            trn!(count, "{n} item moved to {dest}", "{n} items moved to {dest}", dest = dest_name)
                        } else {
                            trn!(count, "{n} item copied to {dest}", "{n} items copied to {dest}", dest = dest_name)
                        };
                        if only_shown { format!("{done} – {}", tr!("only what was shown")) } else { done }
                    }
                    Err(err) => tr!("Error: {error}", error = err),
                }
                .into());
                this.show_change(change, cx);
            })
            .ok();
        });
        self.jobs.push(Job { id, work: Work::Transfer { op, count, dest: dest_path.display().to_string() }, steer, _task: Some(task) });
        cx.notify();
    }

    /// Pastes into `dest` what the clipboard holds that is not on a drive
    /// yet – files another program or computer hands over only now – the
    /// way Explorer does, with its progress and conflict dialogs. What is new
    /// at the top of `dest` afterwards can be undone; what landed is shown
    /// selected (see `show_change`).
    fn paste_from_elsewhere(&mut self, dest: NodeId, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let dest_path = tree.borrow().path(dest);
        let dest_name = dest_path.display().to_string();
        self.message = Some(tr!("Pasting into {dest} …", dest = dest_name).into());
        let work = cx.background_executor().spawn({
            let dest_path = dest_path.clone();
            async move {
                // The names it will have at the top of `dest`.
                let names: Vec<std::ffi::OsString> = platzwart_shell::virtual_files_from_clipboard()
                    .map(|list| crate::clipboard_view::count_virtual(&list).entries)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|entry| match entry.path.components().collect::<Vec<_>>()[..] {
                        [std::path::Component::Normal(name)] => Some(name.to_owned()),
                        _ => None,
                    })
                    .collect();
                // Undo takes only those where nothing was called so yet.
                let fresh: Vec<PathBuf> = names.iter().map(|name| dest_path.join(name)).filter(|path| !path.exists()).collect();
                let before = crate::own_change::Entries::of(&dest_path);
                let result = platzwart_shell::paste_from_clipboard(&dest_path);
                let change = crate::own_change::since(&dest_path, &before, &names).on_disk();
                (result, fresh.into_iter().filter(|path| path.exists()).collect::<Vec<_>>(), change)
            }
        });
        cx.spawn(async move |this, cx| {
            let (result, pasted, change) = work.await;
            this.update(cx, |this, cx| {
                let count = pasted.len();
                this.message = Some(match result {
                    Ok(true) if count == 0 => tr!("Pasted into {dest}", dest = dest_name),
                    Ok(true) => {
                        this.history.push(trn!(count, "Copy {n} item", "Copy {n} items"), undo::Entry::Copied(pasted));
                        trn!(count, "{n} item copied to {dest}", "{n} items copied to {dest}", dest = dest_name)
                    }
                    Ok(false) => tr!("What is on the clipboard cannot be pasted here").to_string(),
                    Err(err) => tr!("Error: {error}", error = err),
                }
                .into());
                this.show_change(change, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Asks before `targets` go – to the Recycle Bin, or for good (`erase`);
    /// drives never do. Only what is shown goes: of a folder holding
    /// something hidden (exclusions, or not among the matches of a search)
    /// its entries shown, and the question says what stays. On yes they go –
    /// found again by their paths, the tree may be a new one then.
    pub(super) fn ask_delete(&mut self, targets: &[NodeId], erase: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let hits: Option<Vec<NodeId>> = self.search.as_ref().map(|s| s.hits.clone());
        let filtering = self.exclusions.is_some() || hits.is_some();
        let (handle, targets) = (tree.handle(), targets.to_vec());
        // On a thread: it goes through all that would go – a big folder
        // holds very many. `None`: nothing to ask; `Some(None)`: nothing shown.
        let work = cx.background_executor().spawn(async move {
            let hits: Option<std::collections::HashSet<NodeId>> = hits.map(|hits| hits.into_iter().collect());
            let tree = handle.view();
            let targets: Vec<NodeId> = targets.into_iter().filter(|&node| tree.node(node).parent != tree.root()).collect();
            if targets.is_empty() {
                return None;
            }
            let plan = crate::trash_dialog::plan(&tree, &targets, hits.as_ref(), filtering);
            if plan.entries.is_empty() {
                return Some(None);
            }
            Some(Some((crate::trash_dialog::question(&tree, &targets, &plan, erase), crate::trash_dialog::paths(&tree, &plan.entries))))
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(asked) = work.await else { return };
            this.update_in(cx, |this, window, cx| {
                let Some((question, paths)) = asked else {
                    this.message = Some(tr!("Nothing shown to delete – what is in it is hidden.").into());
                    return cx.notify();
                };
                let weak = cx.entity().downgrade();
                let _ = crate::trash_dialog::ask(question, window, cx, move |erase, window, cx| {
                    let paths = paths.clone();
                    weak.update(cx, |this, cx| this.delete_paths(paths, erase, window, cx)).ok();
                });
            })
            .ok();
        })
        .detach();
    }

    /// Deletes `paths` on a thread of its own (many entries, large folders
    /// take a while) – an operation that can be paused and cancelled (see
    /// `crate::jobs`); then the tree follows what is gone.
    pub(super) fn delete_paths(&mut self, paths: Vec<PathBuf>, erase: bool, window: &mut Window, cx: &mut Context<Self>) {
        let at = undo::now();
        let count = paths.len();
        let control = Arc::new(platzwart_shell::Control::new());
        let work = cx.background_executor().spawn({
            let control = control.clone();
            async move {
                let (result, placed) = if erase { (shell::erase_all(&paths, &control), Vec::new()) } else { shell::trash_all(&paths, &control) };
                // Where in the trash each one is, where that was told (macOS).
                let mut placed: std::collections::HashMap<PathBuf, PathBuf> = placed.into_iter().collect();
                // What went, as the disk tells.
                let gone: Vec<PathBuf> = paths.into_iter().filter(|p| std::fs::symlink_metadata(p).is_err()).collect();
                let places: Option<Vec<PathBuf>> = gone.iter().map(|p| placed.remove(p)).collect();
                (gone, places.unwrap_or_default(), result)
            }
        });
        let id = self.new_job_id();
        let task = cx.spawn_in(window, {
            let control = control.clone();
            async move |this, cx| {
                let (gone, places, result) = work.await;
                this.update_in(cx, |this, window, cx| {
                    this.end_job(id);
                    this.deleted(gone, places, result, erase, at, control.is_cancelled(), window, cx);
                })
                .ok();
            }
        });
        self.jobs.push(Job { id, work: Work::Delete { count, erase }, steer: Some(Steer::Files(control)), _task: Some(task) });
        cx.notify();
    }

    /// `gone` went (`cancelled`: stopped part way – what went, went);
    /// `places`: where in the trash each of them is, in the same order,
    /// where that was told (macOS) – else empty.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn deleted(
        &mut self,
        gone: Vec<PathBuf>,
        places: Vec<PathBuf>,
        result: Result<(), String>,
        erase: bool,
        at: i64,
        cancelled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.tree.clone() else { return };
        for path in &gone {
            let node = tree.whole().find_path(path);
            if let Some(node) = node {
                tree.borrow_mut().remove(node);
            }
        }
        let done = gone.len();
        let mut message = match result {
            Err(err) => tr!("Not everything could be deleted: {error}", error = err),
            Ok(()) if erase => trn!(done, "{n} item deleted for good", "{n} items deleted for good"),
            Ok(()) if cfg!(windows) => trn!(done, "{n} item moved to the Recycle Bin", "{n} items moved to the Recycle Bin"),
            Ok(()) => trn!(done, "{n} item moved to the Trash", "{n} items moved to the Trash"),
        };
        if cancelled {
            message.push_str(" · ");
            message.push_str(tr!("cancelled"));
        }
        self.message = Some(message.into());
        if done > 0 {
            if !erase {
                self.history.push(trn!(done, "Delete {n} item", "Delete {n} items"), undo::Entry::Trashed { paths: gone, at, places });
            }
            if tree.borrow().ancestors_and_self(self.current).any(|a| tree.borrow().node(a).removed) {
                let alive = tree.borrow().ancestors_and_self(self.current).find(|&a| !tree.borrow().node(a).removed);
                if let Some(alive) = alive {
                    self.open_folder(alive, Origin::Other, window, cx);
                }
            }
            self.pull_tree_changes(cx);
        }
        cx.notify();
    }

    /// Explorer's rule: same drive moves, another drive copies; Ctrl forces
    /// copy, Shift forces move. Which drive each is on is asked on a thread
    /// (on Linux and macOS the disk – see `browse::same_drive`).
    pub(super) fn dropped(&mut self, target: DropTarget, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let DropTarget::Folder(dest) = target;
        // Dragged with the right mouse button: a menu asks what to do.
        if crate::right_drag::take_drop() {
            return self.open_drop_menu(dest, paths, window, cx);
        }
        let dest_path = tree.borrow().path(dest);
        // Dropping something into the folder it already is in does nothing.
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.parent() != Some(dest_path.as_path())).collect();
        if paths.is_empty() || paths.iter().any(|p| dest_path.starts_with(p)) {
            return;
        }
        let modifiers = window.modifiers();
        if modifiers.control || modifiers.shift {
            let op = if modifiers.control { FileOp::Copy } else { FileOp::Move };
            return self.transfer(op, paths, None, dest, false, cx);
        }
        let same_drive = cx.background_executor().spawn({
            let (paths, dest_path) = (paths.clone(), dest_path.clone());
            async move { platzwart_core::browse::same_drive(&paths, &dest_path) }
        });
        cx.spawn(async move |this, cx| {
            let op = if same_drive.await { FileOp::Move } else { FileOp::Copy };
            this.update(cx, |this, cx| {
                // Unless the folder went meanwhile.
                if this.tree.as_ref().is_some_and(|tree| tree.borrow().path(dest) == dest_path) {
                    this.transfer(op, paths, None, dest, false, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Renames in place in the active list, if `node` is in it – `fresh`:
    /// the entry was just made (see `new_entries`).
    pub(super) fn start_inline_rename(&mut self, node: NodeId, fresh: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(table) = self.table().cloned() else { return false };
        let Some(row) = table.read(cx).delegate().row_of(node) else { return false };
        table.update(cx, |t, cx| {
            t.scroll_to_row(row, cx);
            crate::file_list::start_edit(t, node, fresh, window, cx);
        });
        true
    }

    pub(super) fn open_rename_dialog(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if tree.borrow().node(node).parent == tree.borrow().root() {
            return; // Drives are not renamed here.
        }
        let name = tree.borrow().name(node).to_string();
        let weak = cx.entity().downgrade();
        let ask = TextAsk { initial: name, ok: tr!("Rename").into(), valid: valid_name, ..TextAsk::new(tr!("Rename")) };
        ask_text(ask, window, cx, move |new_name, window, cx| {
            weak.update(cx, |this, cx| this.finish_rename(node, &new_name, window, cx)).ok();
        });
    }
}

/// Of what a copy or move meant to bring (moves: from, to; copies: the
/// new entries), what did land, as the disk tells – all of it when it
/// went through, a part when it was stopped. A move counts once its
/// target is there and its source gone: one between drives stopped in the
/// middle leaves its source whole, and the half target was removed.
pub(super) fn landed(moved: Vec<(PathBuf, PathBuf)>, copies: Vec<PathBuf>) -> (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>) {
    let there = |path: &PathBuf| std::fs::symlink_metadata(path).is_ok();
    let moved = moved.into_iter().filter(|(from, to)| there(to) && !there(from)).collect();
    (moved, copies.into_iter().filter(there).collect())
}
