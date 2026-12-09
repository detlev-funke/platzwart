//! New folders and files: made at once under a free name (Explorer's, in
//! the UI language) and named in place in the list, like in Explorer –
//! Enter or leaving the field keeps the name typed, Escape takes the new
//! entry away again. What goes to the disk – making, renaming, taking
//! away – is done on a thread (the folder may be on the network).

use super::*;

/// A folder or file just made with "New", to be named in place.
pub(super) struct Fresh {
    path: PathBuf,
    kind: NewKind,
    /// Since when it waits to be shown in the list; `None` once its name
    /// is edited there.
    waiting: Option<std::time::Instant>,
}

impl Platzwart {
    /// Makes a folder or file in the folder shown and has it named in place.
    pub(super) fn new_entry(&mut self, kind: NewKind, window: &mut Window, cx: &mut Context<Self>) {
        self.new_entry_in(kind, self.current, window, cx);
    }

    /// Makes the folder or file in `folder` under a free name; once the
    /// list shows it, its name is edited in place (see `name_fresh`). A
    /// list showing something else goes to `folder` first.
    pub(super) fn new_entry_in(&mut self, kind: NewKind, folder: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if folder == tree.borrow().root() {
            self.message = Some(tr!("Open a folder first to create something in it").into());
            return cx.notify();
        }
        let dir = tree.borrow().path(folder);
        // Named in the list, it has to show there: a search and its filters
        // go aside (Esc brings them back), a flat list back to the folder.
        if self.search.is_some() || self.search_bar.read(cx).is_set(cx) {
            self.toggle_filters(window, cx);
        }
        if self.flat {
            self.toggle_flat(cx);
        }
        let shown =self.table().is_some_and(|t| *t.read(cx).delegate().mode() == ListMode::Folder(folder));
        if !shown {
            self.open_folder(folder, Origin::Other, window, cx);
        }
        self.create_entry(kind, &dir, None, true, cx);
    }

    /// Makes a folder or file in `dir` on a thread – under `name`, or
    /// (`None`) under a free one after its default name – and selects it
    /// once it is there; `fresh`: then it is named in place (see
    /// `name_fresh`).
    pub(super) fn create_entry(&mut self, kind: NewKind, dir: &std::path::Path, name: Option<&str>, fresh: bool, cx: &mut Context<Self>) {
        if name.is_some_and(|name| !platzwart_core::rename::valid_name(name)) {
            self.message = Some(tr!("Invalid name").into());
            return cx.notify();
        }
        let (dir, name) = (dir.to_path_buf(), name.map(str::to_string));
        let work = cx.background_executor().spawn(async move {
            let mut tries = 0;
            loop {
                let path = match &name {
                    Some(name) => dir.join(name),
                    None => platzwart_core::rename::unique_path(&dir.join(kind.default_name())),
                };
                tries += 1;
                match make_entry(kind, &path) {
                    // The free name taken meanwhile ("New" twice quickly):
                    // the next one.
                    Err(err) if name.is_none() && err.kind() == std::io::ErrorKind::AlreadyExists && tries < 10 => {}
                    made => break (path, made),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let (path, made) = work.await;
            this.update(cx, |this, cx| this.created(kind, path, made, fresh, cx)).ok();
        })
        .detach();
    }

    /// A new entry was made at `path` – or not.
    fn created(&mut self, kind: NewKind, path: PathBuf, made: std::io::Result<()>, fresh: bool, cx: &mut Context<Self>) {
        match made {
            Ok(()) => {
                self.message = Some(tr!("Created: {path}", path = path.display()).into());
                self.history.push(tr!("New").to_string(), undo::Entry::Created(vec![path.clone()]));
                let dirs = path.parent().map(std::path::Path::to_path_buf).into_iter().collect();
                self.show_change(OwnChange { dirs, select: vec![path.clone()], ..OwnChange::default() }, cx);
                if fresh {
                    self.fresh = Some(Fresh { path, kind, waiting: Some(std::time::Instant::now()) });
                }
            }
            Err(err) => self.message = Some(tr!("Could not create: {error}", error = err).into()),
        }
        cx.notify();
    }

    /// On every tick: the entry made last has its name edited in place as
    /// soon as the active list shows it – given up after a while (the list
    /// went elsewhere meanwhile); it then keeps the name it was made with.
    pub(super) fn name_fresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fresh) = &self.fresh else { return };
        let Some(since) = fresh.waiting else { return };
        let node = self.tree.as_ref().and_then(|tree| tree.whole().find_path(&fresh.path));
        if let Some(node) = node
            && self.start_inline_rename(node, true, window, cx)
        {
            if let Some(fresh) = &mut self.fresh {
                fresh.waiting = None;
            }
        } else if since.elapsed() > SELECT_WAIT {
            self.fresh = None;
        }
    }

    /// Editing the name of the entry just made is done: `Some` keeps it
    /// under the name typed (Enter, or the field left), `None` takes it
    /// away again (Escape).
    pub(super) fn finish_new(&mut self, node: NodeId, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let path = tree.borrow().path(node);
        let Some(fresh) = self.fresh.take_if(|fresh| fresh.path == path) else {
            // Not the one made last: a rename like any other.
            if let Some(name) = name.filter(|name| !name.is_empty()) {
                self.finish_rename(node, &name, window, cx);
            }
            return;
        };
        let Some(name) = name else { return self.take_back(fresh, cx) };
        let name = name.trim().to_string();
        if name.is_empty() || path.file_name().is_some_and(|n| *n == *name) {
            return;
        }
        let work = cx.background_executor().spawn({
            let (path, name) = (path.clone(), name.clone());
            async move { shell::rename(&path, &name) }
        });
        cx.spawn(async move |this, cx| {
            let renamed = work.await;
            this.update(cx, |this, cx| {
                match renamed {
                    Ok(new_path) => {
                        // Still one step to undo: the entry made, under its name.
                        this.history.renamed_created(&path, &new_path);
                        this.rename_in_tree(&path, &name);
                        this.message = Some(tr!("Created: {path}", path = new_path.display()).into());
                        this.pull_tree_changes(cx);
                    }
                    Err(err) => this.message = Some(tr!("Could not rename: {error}", error = err).into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Renamed on disk by an own rename: the entry at `from` takes `name`
    /// in the tree – if it is still there (not listed anew already).
    /// Its node, if so.
    pub(super) fn rename_in_tree(&mut self, from: &std::path::Path, name: &str) -> Option<NodeId> {
        let tree = self.tree.clone()?;
        let node = tree.whole().find_path(from)?;
        tree.borrow_mut().rename(node, name);
        Some(node)
    }

    /// Escape on the entry just made: it goes again, and so does its step
    /// in undo – a folder only while empty, a file only while it holds
    /// what it was made with.
    fn take_back(&mut self, fresh: Fresh, cx: &mut Context<Self>) {
        let Fresh { path, kind, .. } = fresh;
        let work = cx.background_executor().spawn({
            let path = path.clone();
            async move { take_away(kind, &path) }
        });
        cx.spawn(async move |this, cx| {
            let removed = work.await;
            this.update(cx, |this, cx| this.taken_back(&path, removed, cx)).ok();
        })
        .detach();
    }

    /// The entry just made at `path` was taken away again – or not.
    fn taken_back(&mut self, path: &std::path::Path, removed: std::io::Result<()>, cx: &mut Context<Self>) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match removed {
            Ok(()) => {
                self.history.forget_created(path);
                self.message = None;
                let dirs = path.parent().map(std::path::Path::to_path_buf).into_iter().collect();
                self.show_change(OwnChange { dirs, gone: vec![path.to_path_buf()], ..OwnChange::default() }, cx);
            }
            Err(err) if err.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                self.message = Some(tr!("“{name}” stays: something is in it now", name = name).into());
            }
            Err(err) => self.message = Some(tr!("“{name}” stays: {error}", name = name, error = err).into()),
        }
        cx.notify();
    }

    pub(super) fn render_new_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        Button::new("new")
            .ghost()
            .icon(Icon::new(IconName::Plus))
            .label(tr!("New"))
            .dropdown_caret(true)
            .tooltip(tr!("Create new (Ctrl+Shift+N: folder, Ctrl+Alt+N: text document)"))
            .dropdown_menu(move |menu, _, _| {
                NewKind::ALL.iter().fold(menu, |menu, &kind| {
                    let weak = weak.clone();
                    menu.item(PopupMenuItem::new(kind.menu_label()).on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.new_entry(kind, window, cx)).ok();
                    }))
                })
            })
            .into_any_element()
    }
}

/// Makes `kind` at `path`: a folder, or a file with what it starts with –
/// never over something there.
fn make_entry(kind: NewKind, path: &std::path::Path) -> std::io::Result<()> {
    match kind {
        NewKind::Folder => std::fs::create_dir(path),
        _ => std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, kind.content())),
    }
}

/// Takes the entry made at `path` away again: a folder only while empty, a
/// file only while it holds what it was made with; gone meanwhile, there
/// is nothing to take away.
fn take_away(kind: NewKind, path: &std::path::Path) -> std::io::Result<()> {
    let content = kind.content();
    match std::fs::symlink_metadata(path) {
        Err(_) => Ok(()),
        Ok(meta) if kind == NewKind::Folder && meta.is_dir() => std::fs::remove_dir(path),
        Ok(meta) if meta.is_file() && meta.len() == content.len() as u64 && std::fs::read(path).is_ok_and(|bytes| bytes == content) => {
            std::fs::remove_file(path)
        }
        Ok(_) => Err(std::io::ErrorKind::DirectoryNotEmpty.into()),
    }
}
