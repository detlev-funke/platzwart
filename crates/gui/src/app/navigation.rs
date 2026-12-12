//! Navigation: going to folders and entries, back and forward, opening what is selected.

use super::*;

impl Platzwart {
    pub(super) fn parent_of(&self, node: NodeId) -> Option<NodeId> {
        let tree = self.tree.as_ref()?.borrow();
        let parent = tree.node(node).parent;
        (parent != NO_NODE).then_some(parent)
    }

    /// Connects to the remote host `name` in a panel of its own next to the
    /// Files panels (or brings up the one open).
    pub(super) fn open_remote(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.remote_panels.iter().find(|r| r.read(cx).profile.name == name).cloned() {
            let id = PanelId::from(open.entity_id());
            self.dock.update(cx, |area, cx| area.select_panel(id, window, cx));
            return;
        }
        let Some(profile) = crate::hosts::find(name) else { return };
        let panel = cx.new(|cx| RemotePanel::new(profile, window, cx));
        self.add_remote_panel(panel.clone(), window, cx);
        panel.update(cx, |p, cx| p.start(window, cx));
    }

    /// `panel` beside the Files panels: its downloads go to the folder
    /// shown, which is listed again after one.
    pub(super) fn add_remote_panel(&mut self, panel: Entity<RemotePanel>, window: &mut Window, cx: &mut Context<Self>) {
        let app = cx.entity().downgrade();
        let (folder_app, change_app) = (app.clone(), app.clone());
        panel.update(cx, |p, _| {
            p.set_local(
                Rc::new(move |cx| folder_app.upgrade().and_then(|a| a.read(cx).current_folder_path())),
                Rc::new(move |folder, cx| {
                    change_app
                        .update(cx, |this, cx| this.show_change(OwnChange { dirs: vec![folder], ..OwnChange::default() }, cx))
                        .ok();
                }),
            );
        });
        let panel_id = panel.entity_id();
        panels::register(
            panel_id,
            PanelFrame {
                title: tr!("Remote host"),
                roams: false,
                on_close: Rc::new(move |window, cx| {
                    app.update(cx, |this, cx| {
                        if let Some(panel) = this.remote_panel(panel_id, cx) {
                            this.dock.update(cx, |area, cx| area.remove_panel(panel, window, cx));
                        }
                        panels::unregister(panel_id);
                        this.tidy_docks(window, cx);
                    })
                    .ok();
                }),
            },
        );
        self.remote_panels.push(panel.clone());
        self.dock.update(cx, |area, cx| area.add_panel_view(panel_handle(panel), DockPlacement::Center, None, window, cx));
        cx.notify();
    }

    /// The remote panel the keyboard is in, if any.
    pub(super) fn remote_focused(&self, window: &Window, cx: &App) -> Option<Entity<RemotePanel>> {
        self.remote_panels.iter().find(|p| p.focus_handle(cx).contains_focused(window, cx)).cloned()
    }

    /// Whether a console (the one or one of their own) has the keyboard.
    pub(super) fn console_focused(&self, window: &Window, cx: &App) -> bool {
        self.console.read(cx).is_focused(window, cx) || self.own_consoles.iter().any(|(c, _)| c.read(cx).is_focused(window, cx))
    }

    pub(super) fn on_console_event(&mut self, from: &Entity<ConsolePanel>, event: &ConsoleEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ConsoleEvent::Detached(panel) => self.add_own_console(from, panel.clone(), window, cx),
            ConsoleEvent::Emptied => self.close_own_console(from.entity_id(), window, cx),
        }
    }

    /// A console tab made a panel of its own: into the dock, as a tab
    /// beside the console it came from (from there it may go anywhere).
    pub(super) fn add_own_console(&mut self, from: &Entity<ConsolePanel>, panel: Entity<ConsolePanel>, window: &mut Window, cx: &mut Context<Self>) {
        let id = panel.entity_id();
        let app = cx.entity().downgrade();
        panels::register(
            id,
            PanelFrame {
                title: tr!("Console"),
                roams: true,
                on_close: Rc::new(move |window, cx| {
                    app.update(cx, |this, cx| this.close_own_console(id, window, cx)).ok();
                }),
            },
        );
        let subscription =
            cx.subscribe_in(&panel, window, |this, from, event: &ConsoleEvent, window, cx| this.on_console_event(from, event, window, cx));
        self.own_consoles.push((panel.clone(), subscription));
        let source = PanelId::from(from.entity_id());
        self.dock.update(cx, |area, cx| {
            let places = [DockPlacement::Bottom, DockPlacement::Center, DockPlacement::Left, DockPlacement::Right];
            let home = places.into_iter().find_map(|p| area.layout(p).and_then(|tree| tree.find_panel_node(source)).map(|node| (p, node)));
            area.add_panel_view(panel_handle(panel.clone()), home.map_or(DockPlacement::Bottom, |(p, _)| p), None, window, cx);
            if let Some((_, node)) = home {
                area.move_panel(PanelId::from(id), InsertTarget::Tabs { node, ix: None, activate: true }, window, cx);
            }
        });
        panel.update(cx, |p, cx| p.give_focus(window, cx));
        cx.notify();
    }

    /// A console of its own closed (or its last tab gone).
    pub(super) fn close_own_console(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.own_consoles.iter().position(|(p, _)| p.entity_id() == id) else { return };
        let (panel, _subscription) = self.own_consoles.remove(ix);
        self.dock.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        panels::unregister(id);
        self.tidy_docks(window, cx);
        cx.notify();
    }

    pub(super) fn remote_panel(&mut self, id: EntityId, cx: &App) -> Option<Entity<RemotePanel>> {
        let ix = self.remote_panels.iter().position(|p| p.entity_id() == id)?;
        let _ = cx;
        Some(self.remote_panels.remove(ix))
    }

    /// Sends files to a LocalSend device: those dropped, or the selection.
    pub(super) fn send_nearby(&mut self, device: String, paths: Vec<PathBuf>, from: AnyWindowHandle, cx: &mut Context<Self>) {
        let paths = if paths.is_empty() {
            let (Some(tree), Some(table)) = (self.tree.clone(), self.table()) else { return };
            let selection = table.read(cx).delegate().selection();
            let tree = tree.borrow();
            selection.into_iter().filter(|&n| !tree.node(n).is_dir()).map(|n| tree.path(n)).collect()
        } else {
            paths.into_iter().filter(|p| p.is_file()).collect::<Vec<_>>()
        };
        if paths.is_empty() {
            self.message = Some(tr!("Select files to send (folders are not sent).").into());
            return cx.notify();
        }
        self.nearby.update(cx, |n, cx| n.send(&device, paths, from, cx));
    }

    /// A LocalSend device offers files: accept or decline.
    pub(super) fn ask_offer(&mut self, offer: platzwart_localsend::Offer, window: &mut Window, cx: &mut Context<Self>) {
        let nearby = self.nearby.clone();
        let total = offer_total(&offer.files);
        let names: Vec<String> = offer.files.iter().take(8).map(|(name, _)| name.clone()).collect();
        let more = offer.files.len().saturating_sub(names.len());
        let list = if more > 0 { format!("{} …", names.join(", ")) } else { names.join(", ") };
        let text = trn!(
            offer.files.len(),
            "“{device}” wants to send {n} file ({size}):",
            "“{device}” wants to send {n} files ({size}):",
            device = offer.from.alias,
            size = format::bytes(total)
        );
        let target = tr!("They go to {folder}.", folder = crate::nearby::downloads().display());
        let id = offer.id;
        let answer = |yes: bool| {
            let nearby = nearby.clone();
            move |_: &mut Window, cx: &mut App| nearby.read(cx).answer(id, yes)
        };
        // It comes unasked, maybe while typing: Enter declines.
        let choices =
            Choices::new(vec![Choice::new(tr!("Decline"), Kind::Plain, answer(false)), Choice::new(tr!("Accept"), Kind::Plain, answer(true))], 0, cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title("LocalSend")
                .w(px(480.))
                .child(
                    v_flex()
                        .gap_2()
                        .text_sm()
                        .child(text.clone())
                        .child(div().text_xs().child(list.clone()))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(target.clone())),
                )
                .choices(&choices, window, cx)
        });
    }

    /// The dialog for the remote hosts; the tree lists them anew after "Save".
    pub(super) fn manage_hosts(&mut self, select: Option<&str>, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let folders = self.folders.clone();
        crate::host_dialog::open(
            select,
            new,
            window,
            cx,
            Rc::new(move |_, cx| {
                folders.update(cx, |f, cx| f.refresh(cx));
            }),
        );
    }

    /// The folder shown, as a path (`None` on "This PC").
    pub(super) fn current_folder_path(&self) -> Option<PathBuf> {
        let tree = self.tree.as_ref()?.borrow();
        (self.current != tree.root()).then(|| tree.path(self.current))
    }

    /// Opens folder `node`. The folder tree shows it where the folder shown
    /// now is shown – below the Quick access entry (or subst drive) one went
    /// in by, if it lies inside it, as Explorer does.
    pub(super) fn open_folder(&mut self, node: NodeId, origin: Origin, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.place.clone();
        self.open_folder_at(node, origin, &place, window, cx);
    }

    /// Opens folder `node`, shown in the tree below the Quick access entry
    /// or subst drive `place` names if it lies inside it, else in its own
    /// place (unless the tree itself opened it: then where it was clicked).
    pub(super) fn open_folder_at(&mut self, node: NodeId, origin: Origin, place: &Place, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        if !tree.borrow().node(node).is_dir() {
            return;
        }
        let ix = self.navigation_target(window, cx);
        if origin != Origin::Shortcut {
            self.folders.update(cx, |f, cx| f.record_visit(node, cx));
        }
        if origin != Origin::History && node != self.current {
            let here = self.visit_here(cx);
            self.back.push(here);
            self.forward.clear();
        }
        // A list from the details panel ("JPG files in …") belongs to its
        // folder: going up (or anywhere outside it) ends it.
        if self.search.as_ref().is_some_and(|s| s.from_details && leaves(&tree.borrow(), s.scope, node)) {
            self.clear_search(cx);
        }
        self.current = node;
        // A network drive or a folder in the network is read now if it
        // waits for that; the network looks for its computers.
        self.index.update(cx, |index, _| index.open(&tree, node));
        self.refresh_list(ix, cx);
        self.views[ix].table.update(cx, |t, cx| {
            t.scroll_to_row(0, cx);
            cx.notify();
        });
        if origin != Origin::FolderTree && origin != Origin::Shortcut {
            self.folders.update(cx, |f, cx| f.reveal_in(node, place, cx));
        }
        // Where it is shown now, for what is opened from here, the history
        // and the Files panel.
        self.place = self.folders.read(cx).place();
        self.views[ix].place = self.place.clone();
        if origin != Origin::Treemap {
            self.treemap.update(cx, |t, cx| t.show(node, cx));
        }
        self.set_address(node, window, cx);
        self.update_details(cx);
        // A folder that may not be read: offer to open it with administrator
        // rights (only when opened, never while scanning; once per folder).
        // Not in the network: it may not answer for long, and administrator
        // rights do not help there.
        let path = tree.borrow().path(node);
        if node != tree.borrow().root()
            && !in_network(&path, &self.drives)
            && shell::is_locked(&path)
            && self.access_asked.insert(path.clone())
        {
            self.offer_elevation(path, window, cx);
        }
        cx.notify();
    }

    /// "No access": a dialog offering a Platzwart with administrator rights
    /// there (Windows asks first) – or only a note where that cannot be.
    pub(super) fn offer_elevation(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        if !shell::can_elevate() {
            self.message = Some(tr!("No access to “{name}”.", name = name).into());
            return;
        }
        let weak = cx.entity().downgrade();
        let elevate = move |window: &mut Window, cx: &mut App| {
            let Some(app) = weak.upgrade() else { return };
            let say = |weak: &WeakEntity<Platzwart>, text: String, cx: &mut AsyncApp| {
                weak.update(cx, |this, cx| {
                    this.message = Some(text.into());
                    cx.notify();
                })
                .ok();
            };
            // What this window holds goes over; once the new one has it,
            // this window closes.
            let file = match app.read(cx).handover(window, cx).write() {
                Ok(file) => file,
                Err(err) => {
                    let text = tr!("Could not start as administrator: {error}", error = err);
                    app.update(cx, |this, cx| {
                        this.message = Some(text.into());
                        cx.notify();
                    });
                    return;
                }
            };
            let started = shell::open_elevated(path.clone(), file.clone(), crate::explorer_menu::window_handle(window));
            let weak = weak.clone();
            let this_window = window.window_handle();
            cx.spawn(async move |cx| {
                let result = started.await;
                if let Ok(true) = result {
                    // This window goes over; the others stay (with none
                    // left, this Platzwart ends).
                    return cx.update(|cx| {
                        this_window.update(cx, |_, window, _| window.remove_window()).ok();
                    });
                }
                crate::handover::remove(&file);
                match result {
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(err) => say(&weak, tr!("Could not start as administrator: {error}", error = err), cx),
                    Ok(_) => say(&weak, tr!("Platzwart did not start with administrator rights.").to_string(), cx),
                }
            })
            .detach();
        };
        let choices = Choices::new(
            vec![
                Choice::cancel(tr!("Cancel")),
                Choice::new(tr!("Open as administrator"), Kind::Plain, elevate).icon(IconName::ShieldCheck),
            ],
            1,
            cx,
        );
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(tr!("No access"))
                .w(px(460.))
                .child(
                    v_flex()
                        .gap_2()
                        .text_sm()
                        .child(tr!("Platzwart may not open “{name}”.", name = name))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(tr!(
                            "Windows can open it with administrator rights: Platzwart starts again with them and goes on where you are now; this window closes."
                        ))),
                )
                .choices(&choices, window, cx)
        });
    }

    /// What this run holds beyond the settings, for the Platzwart that goes
    /// on in its place (see `crate::handover`).
    pub(super) fn handover(&self, window: &Window, cx: &App) -> Handover {
        let tree = self.tree.as_ref().map(|t| t.borrow());
        let folder = |node: NodeId| tree.as_ref().filter(|t| node != t.root()).map(|t| t.path(node));
        // A list from the details panel is no search to repeat.
        let scope = self.search.as_ref().filter(|s| !s.from_details).map(|s| folder(s.scope));
        let search = self.search_bar.read(cx).snapshot(cx).to_handover(scope);
        let views = self
            .views
            .iter()
            .enumerate()
            .map(|(ix, view)| {
                let list = view.table.read(cx).delegate();
                let shown = match list.mode() {
                    ListMode::Folder(node) if ix != self.active => *node,
                    _ => self.current,
                };
                handover::View {
                    folder: folder(shown),
                    pinned: view.panel.read(cx).pinned,
                    sort: list.sort_choices().into_iter().find(|(_, sorted)| *sorted).map(|(title, _)| title.to_string()),
                    descending: list.is_descending(),
                }
            })
            .collect();
        Handover {
            window: Some(window.window_bounds()),
            search,
            exclusions_on: self.exclusion_editor.read(cx).is_active(),
            flat: self.flat && !self.flat_by_search,
            views,
            active: self.active,
            back: self.back.iter().map(|v| folder(v.folder)).collect(),
            forward: self.forward.iter().map(|v| folder(v.folder)).collect(),
        }
    }

    /// Opens `folder` once the scan has found it (the folder from the
    /// command line, or of the window Ctrl+N was pressed in).
    pub fn start_at(&mut self, folder: PathBuf) {
        self.start_path = Some(folder);
    }

    /// Ctrl+N: another window, on the folder shown here, a little offset.
    pub(super) fn open_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.tree.as_ref().map(|t| t.borrow()).filter(|t| self.current != t.root()).map(|t| t.path(self.current));
        let mut bounds = window.bounds();
        bounds.origin += point(px(32.), px(32.));
        crate::app_window::open(Some(WindowBounds::Windowed(bounds)), folder, None, cx);
    }

    /// Goes on where the Platzwart that started this one was (see
    /// `crate::handover`): what can be set now is set now; folders once the
    /// scan has found them, the way back and the search once it is done.
    pub fn take_over(&mut self, handover: Handover, window: &mut Window, cx: &mut Context<Self>) {
        let search = handover.search;
        let snapshot = SearchSnapshot::from_handover(&search);
        self.search_bar.update(cx, |bar, cx| bar.restore(snapshot, window, cx));
        if handover.exclusions_on {
            // Quietly: told, the app would search at once – in a tree
            // just begun.
            self.exclusion_editor.update(cx, |e, cx| e.restore_active(true, cx));
            let (_, exclusions) = self.search_options(cx);
            self.apply_exclusions(exclusions, cx);
        }
        if handover.flat {
            self.flat = true;
            self.flat_by_search = false;
        }
        // As many Files panels, sorted the same way; the active one shows the
        // folder from the command line.
        while self.views.len() < handover.views.len() {
            self.new_view(window, cx);
        }
        let mut folders = Vec::new();
        for (ix, view) in handover.views.into_iter().enumerate() {
            let FileView { panel, table, .. } = &self.views[ix];
            panel.update(cx, |p, cx| {
                p.pinned = view.pinned;
                cx.notify();
            });
            table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                if let Some(sort) = &view.sort {
                    list.sort_by_title(sort);
                }
                list.set_descending(view.descending);
                t.refresh(cx);
            });
            if ix != handover.active
                && let Some(folder) = view.folder
            {
                folders.push((ix, folder));
            }
        }
        self.active = handover.active.min(self.views.len().saturating_sub(1));
        self.arriving = Some(Arriving { views: folders, back: handover.back, forward: handover.forward, scope: search.scope });
        cx.notify();
    }

    /// What came over (see `take_over`), as far as the scan has found it:
    /// the other lists' folders one by one; once it is done, the way back
    /// and forward and the search.
    pub(super) fn arrive(&mut self, tree: &SharedTree, cx: &mut Context<Self>) {
        let Some(arriving) = &mut self.arriving else { return };
        let views = &self.views;
        arriving.views.retain(|(ix, folder)| {
            let Some(node) = tree.borrow().find_path(folder) else { return true };
            if let Some(view) = views.get(*ix) {
                view.table.update(cx, |t, cx| {
                    t.delegate_mut().set_mode(ListMode::Folder(node));
                    t.refresh(cx);
                });
            }
            false
        });
        if self.index.read(cx).scanning().is_some() {
            return;
        }
        let Some(arriving) = self.arriving.take() else { return };
        let find = |folder: &Option<PathBuf>| {
            let tree = tree.borrow();
            folder.as_ref().map_or(Some(tree.root()), |f| tree.find_path(f))
        };
        // Folders opened meanwhile come after those handed over.
        let navigated = !self.back.is_empty();
        let mut back: Vec<Visit> = arriving.back.iter().filter_map(find).map(Visit::plain).collect();
        back.append(&mut self.back);
        self.back = back;
        if !navigated {
            self.forward = arriving.forward.iter().filter_map(find).map(Visit::plain).collect();
        }
        match arriving.scope {
            // The search again, where it was (unless one was started meanwhile).
            Some(scope) if self.search.is_none() => {
                let scope = find(&scope).unwrap_or_else(|| tree.borrow().root());
                self.search = Some(ActiveSearch { scope, hits: Vec::new(), contents: None, summary: String::new(), from_details: false, by_name: None, reading: None, shown: false });
                self.refresh_filters(cx);
            }
            // Lists among the exclusions: their files, now all found.
            _ if self.exclusion_editor.read(cx).is_active() => {
                let (_, exclusions) = self.search_options(cx);
                self.apply_exclusions(exclusions, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Back (`forward == false`) or forward in the history, skipping
    /// folders that are gone.
    pub(super) fn go_history(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        loop {
            let next = if forward { self.forward.pop() } else { self.back.pop() };
            let Some(Visit { folder: node, place, .. }) = next else { return };
            // Moved along when the folder above it was listed again.
            let node = tree.borrow().moved(node).unwrap_or(node);
            if tree.borrow().node(node).removed {
                continue;
            }
            let here = self.visit_here(cx);
            if forward { self.back.push(here) } else { self.forward.push(here) }
            // Where the tree showed it then (below a Quick access entry, say).
            self.open_folder_at(node, Origin::History, &place, window, cx);
            return;
        }
    }

    /// The folder shown, with the search and the filters it is shown with
    /// and where the tree shows it: a step of the history.
    pub(super) fn visit_here(&self, cx: &App) -> Visit {
        Visit { folder: self.current, filters: Rc::new(self.filters_now(cx)), place: self.place.clone() }
    }

    pub(super) fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(parent) = self.parent_of(self.current) {
            let from = self.current;
            self.open_folder(parent, Origin::Other, window, cx);
            self.select_in_list(from, cx);
        }
    }

    pub(super) fn set_address(&self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let text = address_of(&tree.borrow(), node);
        // The whole path in the window title too.
        window.set_window_title(&format!("{text} – Platzwart"));
        self.address.update(cx, |input, cx| input.set_value(text, window, cx));
        let name = crate::model::display_name(&tree.borrow(), node).to_string();
        let line = self.search_bar.read(cx).line.clone();
        line.update(cx, |input, cx| input.set_placeholder(tr!("Search {name}", name = name), window, cx));
    }

    pub(super) fn go_to_typed_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let text = self.address.read(cx).value().trim().to_string();
        let found = {
            let tree = tree.borrow();
            let network = tree.network();
            if text.is_empty() || text == crate::model::display_name(&tree, tree.root()) || text == tree.display_name(tree.root()) {
                Some(tree.root())
            } else if network.is_some_and(|n| text == crate::model::display_name(&tree, n) || text == tree.display_name(n)) {
                network
            } else {
                tree.find_path(&PathBuf::from(&text))
            }
        };
        // In the network: what is missing on the way is looked for first.
        if found.is_none()
            && let Some(unc) = UncPath::parse(&text)
        {
            self.go_to_network(unc, cx);
            return;
        }
        // A path typed: the tree shows it in its own place, not below the
        // Quick access entry the folder shown now is shown below.
        match found {
            Some(node) if tree.borrow().node(node).is_dir() => self.open_folder_at(node, Origin::Other, &Place::Own, window, cx),
            Some(node) => {
                if let Some(parent) = self.parent_of(node) {
                    self.open_folder_at(parent, Origin::Other, &Place::Own, window, cx);
                    self.select_in_list(node, cx);
                }
            }
            None => {
                self.message = Some(tr!("“{path}” not found (not scanned yet?)", path = text).into());
                cx.notify();
            }
        }
    }

    /// Goes to `path` in the network once it is in the tree: the index looks
    /// for what is missing on the way (see `Index::reach`); what cannot be
    /// reached comes back as a message (see `network_trouble`).
    pub(super) fn go_to_network(&mut self, path: UncPath, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let target = path.path();
        self.message = Some(looking_for(&target));
        self.start_path = Some(target);
        self.index.update(cx, |index, cx| index.reach(&tree, path, cx));
        cx.notify();
    }

    /// A place in the network cannot be reached: the window that wanted to
    /// go there (or shows it) says why – and asks for a login where one
    /// would help, then goes on there.
    pub(super) fn network_trouble(&mut self, trouble: &Trouble, window: &mut Window, cx: &mut Context<Self>) {
        let below = |path: &std::path::Path| {
            UncPath::parse(&path.to_string_lossy()).is_some_and(|p| crate::index::network::below(&p, &trouble.path))
        };
        let wanted = self.start_path.as_deref().is_some_and(below);
        let shown = self
            .current_folder_path()
            .is_some_and(|p| p.to_string_lossy().to_lowercase() == trouble.path.to_string_lossy().to_lowercase());
        if !wanted && !shown {
            return;
        }
        let target = if wanted { self.start_path.take() } else { None };
        if trouble.wants != Wants::Nothing && !window.has_active_dialog(cx) {
            self.ask_login(trouble, target, window, cx);
        }
        let path = trouble.path.display();
        self.message = Some(
            match &trouble.error {
                Some(error) => tr!("“{path}” cannot be reached: {error}", path = path, error = error),
                None => tr!("“{path}” not found", path = path),
            }
            .into(),
        );
        cx.notify();
    }

    /// Asks for the login `trouble` wants; given, it goes on to `target`
    /// (the folder that was wanted) – else to what is shown.
    fn ask_login(&mut self, trouble: &Trouble, target: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = UncPath::parse(&trouble.path.to_string_lossy()) else { return };
        let Some(server) = place.parts().first().cloned() else { return };
        let share = place.share().map(str::to_string);
        let ask = crate::login_dialog::LoginAsk {
            place: trouble.path.display().to_string(),
            server: server.clone(),
            wants: trouble.wants,
            error: trouble.error.clone(),
        };
        let weak = cx.entity().downgrade();
        crate::login_dialog::ask_login(ask, window, cx, move |login, _, cx| {
            let (server, share, target) = (server.clone(), share.clone(), target.clone());
            weak.update(cx, |this, cx| this.log_in(server, share, login, target, cx)).ok();
        });
    }

    /// Logs in (see `ask_login`); meanwhile the window says so.
    fn log_in(&mut self, server: String, share: Option<String>, login: Login, target: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let then = target.as_ref().and_then(|path| UncPath::parse(&path.to_string_lossy()));
        let place = match &share {
            Some(share) => format!(r"\\{server}\{share}"),
            None => format!(r"\\{server}"),
        };
        self.message = Some(logging_in(&place));
        if let Some(target) = target {
            self.start_path = Some(target);
        }
        self.index.update(cx, |index, _| index.log_in(&tree, server, share, login, then));
        cx.notify();
    }

    /// A login went through: no more "logging in".
    pub(super) fn logged_in(&mut self, place: &std::path::Path, cx: &mut Context<Self>) {
        if self.message.as_ref() == Some(&logging_in(&place.display().to_string())) {
            self.message = None;
            cx.notify();
        }
    }

    /// `nodes` (from the details panel: the files of a type …) as a filter
    /// on the tree and the lists, shown flat, largest first.
    pub(super) fn show_files(&mut self, title: &str, nodes: Vec<NodeId>, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.navigation_target(window, cx);
        self.activate_view(ix, cx);
        let count = nodes.len() as u64;
        let summary = trn!(count, "{title}: {n} file", "{title}: {n} files", title = title);
        self.search = Some(ActiveSearch { scope: self.current, hits: nodes, contents: None, summary, from_details: true, by_name: None, reading: None, shown: false });
        self.flat_for_search();
        self.apply_search_filter(cx);
        self.views[ix].table.update(cx, |t, cx| {
            let list = t.delegate_mut();
            list.sort_by_title(tr!("Size"));
            list.set_descending(true);
            t.refresh(cx);
            t.scroll_to_row(0, cx);
            cx.notify();
        });
        cx.notify();
    }

    /// What list `ix` shows: the folder (restricted to the matches while
    /// searching), or – flat – all files below it (the matches below it).
    pub(super) fn refresh_list(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.show_in_list(ix, false, cx);
    }

    /// [`Self::refresh_list`], and built anew even if it shows the same
    /// entries: what filters and sizes them changed.
    pub(super) fn rebuild_list(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.show_in_list(ix, true, cx);
    }

    fn show_in_list(&mut self, ix: usize, always: bool, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let Some(view) = self.views.get(ix) else { return };
        let started = std::time::Instant::now();
        let mode = self.list_mode();
        view.table.update(cx, |t, cx| {
            let list = t.delegate_mut();
            // Another place: other columns (folder or flat) or another
            // sort order (each folder has its own) – the head reads them
            // anew, or its arrow stays where the last place had it.
            let refresh = !list.mode().same_place(&mode);
            if *list.mode() != mode {
                list.set_mode(mode);
            } else if always {
                list.rebuild();
            }
            if refresh {
                t.refresh(cx);
            }
            cx.notify();
        });
        if self.flat {
            // A long list is built on a thread: what that took counts too.
            let structure = tree.borrow().structure_version();
            let mut built = Built::since(started, structure);
            built.cost = built.cost.max(view.table.read(cx).delegate().build_cost());
            self.flat_built = Some(built);
        }
    }

    /// What the active list shows: the folder (restricted to the matches
    /// while searching), or – flat – the files below it (the matches below
    /// it). Worked out as the list is built.
    fn list_mode(&self) -> ListMode {
        if !self.flat {
            return ListMode::Folder(self.current);
        }
        ListMode::Flat(match &self.search {
            Some(active) => Flat::Given(Arc::new(active.hits.clone()), self.current),
            None => Flat::Below(self.current),
        })
    }

    pub(super) fn toggle_flat(&mut self, cx: &mut Context<Self>) {
        self.flat = !self.flat;
        // Switched by hand: stays so when the search ends.
        self.flat_by_search = false;
        self.refresh_list(self.active, cx);
        cx.notify();
    }

    pub(super) fn select_in_list(&mut self, node: NodeId, cx: &mut Context<Self>) {
        if let Some(table) = self.table().cloned() {
            table.update(cx, |t, cx| {
                t.delegate_mut().select_only(node);
                if let Some(row) = t.delegate().row_of(node) {
                    t.scroll_to_row(row, cx);
                }
                cx.notify();
            });
        }
        self.treemap.update(cx, |t, cx| t.highlight(Some(node), cx));
    }

    /// Selects in the active list what of `nodes` it shows, or the folder
    /// shown that they went into (see `select_shown`), and scrolls there.
    pub(super) fn select_in_list_all(&mut self, nodes: &[NodeId], cx: &mut Context<Self>) {
        let Some(table) = self.table().cloned() else { return };
        let first = table.update(cx, |t, cx| {
            let row = t.delegate_mut().select_shown(nodes)?;
            t.scroll_to_row(row, cx);
            cx.notify();
            t.delegate().cursor()
        });
        if let Some(first) = first {
            self.treemap.update(cx, |t, cx| t.highlight(Some(first), cx));
        }
    }

    /// Double-click or Enter: open folders here, files with their program.
    pub(super) fn activate(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let (is_dir, path) = {
            let tree = tree.borrow();
            (tree.node(node).is_dir(), tree.path(node))
        };
        let list = {
            let tree = tree.borrow();
            crate::marks::list_name(tree.name(node)).map(|name| {
                let folder = tree.node(node).parent;
                tr!("List “{name}” in “{folder}”", name = name, folder = tree.display_name(folder))
            })
        };
        if is_dir {
            // Inside a pinned panel, opening a folder also goes to another panel.
            self.open_folder(node, Origin::Other, window, cx);
        } else if let Some(title) = list {
            // A file list opened here: the files on it, as a list of their
            // own – the lists in its folder read on a thread.
            let (key, handle) = (tree.key(), tree.handle());
            let read = cx.background_executor().spawn(async move { crate::marks::files_of(&handle.view(), node) });
            cx.spawn_in(window, async move |this, cx| {
                let files = read.await;
                this.update_in(cx, |this, window, cx| {
                    // Found in a tree since replaced: they mean nothing in the new one.
                    if this.tree.as_ref().is_some_and(|tree| tree.key() == key) {
                        this.show_files(&title, files, window, cx);
                    }
                })
                .ok();
            })
            .detach();
        } else {
            shell::open(&path, cx);
        }
    }
}

/// What the address says for folder `node`: its path – "This PC" and the
/// network by name.
pub(super) fn address_of(tree: &TreeView, node: NodeId) -> String {
    if node == tree.root() || Some(node) == tree.network() {
        crate::model::display_name(tree, node).to_string()
    } else {
        tree.path(node).display().to_string()
    }
}

/// What an offer's files come to – never wrapping round: the sizes are what
/// the other device says.
fn offer_total(files: &[(String, u64)]) -> u64 {
    files.iter().fold(0u64, |total, (_, size)| total.saturating_add(*size))
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_offers_total_does_not_wrap() {
        assert_eq!(super::offer_total(&[("a".into(), 3), ("b".into(), 4)]), 7);
        assert_eq!(super::offer_total(&[("a".into(), u64::MAX), ("b".into(), 6)]), u64::MAX);
        assert_eq!(super::offer_total(&[]), 0);
    }
}
