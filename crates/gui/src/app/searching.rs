//! The search: running what the search field (`crate::search_bar`) asks
//! for, showing the matches and leaving them; [Esc] putting it all aside.

use super::*;

impl Platzwart {
    pub(super) fn schedule_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_search = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            this.update(cx, |this, cx| this.refresh_filters(cx)).ok();
        }));
    }

    pub(super) fn search_options(&self, cx: &App) -> (SearchOptions, Exclusions) {
        let options = self.search_bar.read(cx).options(cx);
        let editor = self.exclusion_editor.read(cx);
        let mut exclusions = editor.exclusions().clone();
        // `&1` among the exclusions: the files on those lists, found in this tree.
        let lists = editor.lists();
        if !lists.is_empty()
            && let Some(tree) = &self.tree
        {
            let tree = tree.borrow();
            exclusions.nodes = std::sync::Arc::new(crate::marks::members(&tree, tree.root(), &lists).into_iter().collect());
        }
        (options, exclusions)
    }

    /// Hide excluded entries everywhere and leave them out of all sizes.
    pub(super) fn apply_exclusions(&mut self, exclusions: Exclusions, cx: &mut Context<Self>) {
        let active = (!exclusions.is_empty()).then(|| Rc::new(exclusions));
        if active.as_deref() == self.exclusions.as_deref() {
            return;
        }
        self.exclusions = active;
        if let Some(tree) = &self.tree {
            tree.set_exclusions(self.exclusions.as_deref());
        }
        self.pull_tree_changes(cx);
    }

    /// The exclusions changed (also many times a second while the size
    /// slider is dragged). Applying them recounts the whole tree, so updates
    /// come at most every three times their own cost; in between the slider
    /// moves freely, and the last change is always applied.
    pub(super) fn exclusions_changed(&mut self, cx: &mut Context<Self>) {
        if self.exclusions_pending.is_some() {
            return; // Already waiting; it reads the newest values then.
        }
        let wait = self.exclusions_cost.map_or(Duration::ZERO, |(at, cost)| (cost * 3).saturating_sub(at.elapsed()));
        if wait.is_zero() {
            self.apply_exclusions_now(cx);
            return;
        }
        self.exclusions_pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                this.exclusions_pending = None;
                this.apply_exclusions_now(cx);
            })
            .ok();
        }));
    }

    pub(super) fn apply_exclusions_now(&mut self, cx: &mut Context<Self>) {
        let started = std::time::Instant::now();
        self.refresh_filters(cx);
        self.exclusions_cost = Some((std::time::Instant::now(), started.elapsed()));
    }

    /// Everything that filters what is shown, applied anew: the exclusions
    /// (the editor's), then the search (the search field's).
    pub(super) fn refresh_filters(&mut self, cx: &mut Context<Self>) {
        let (options, exclusions) = self.search_options(cx);
        self.apply_exclusions(exclusions.clone(), cx);
        self.run_query(options, &exclusions, cx);
    }

    /// "Flat" goes on for a search – matches are expected as one list – and
    /// off again when it is cleared (unless it was switched on by hand).
    pub(super) fn flat_for_search(&mut self) {
        if !self.flat {
            self.flat = true;
            self.flat_by_search = true;
        }
    }

    /// Searches for `options` (no search: ends the one there is), leaving
    /// out what `exclusions` leave out.
    fn run_query(&mut self, options: SearchOptions, exclusions: &Exclusions, cx: &mut Context<Self>) {
        self.pending_search = None;
        let Some(tree) = self.tree.clone() else { return };
        // `&1` in the search: only the files on those lists.
        let lists = self.search_bar.read(cx).lists();
        let query = match Query::new(&options) {
            Ok(Some(query)) => Some(query),
            Ok(None) if !lists.is_empty() => None,
            Ok(None) => return self.clear_search(cx),
            Err(err) => {
                self.message = Some(tr!("Invalid regular expression: {error}", error = err).into());
                return cx.notify();
            }
        };
        let scope = self.search.as_ref().map_or(self.current, |s| s.scope);
        let scope_name = tree.borrow().display_name(scope).to_string();

        // Contents only with terms; chips alone are a matter of names.
        let active = match &query {
            Some(query) if options.contents && query.has_terms() => {
                let listed = (!lists.is_empty()).then(|| crate::marks::members(&tree.borrow(), scope, &lists));
                let files: Vec<_> = search::files_below(&tree.borrow(), scope, exclusions)
                    .into_iter()
                    .filter(|(node, path)| listed.as_ref().is_none_or(|l| l.contains(node)) && query.accepts_path(path))
                    .collect();
                let summary =
                    trn!(files.len(), "Searching {n} file in {folder} …", "Searching {n} files in {folder} …", folder = scope_name);
                let contents = Some(search::search_contents(files, query, content_memory::cache(cx)));
                ActiveSearch { scope, hits: Vec::new(), contents, summary, from_details: false, by_name: None }
            }
            _ => {
                let started = std::time::Instant::now();
                let hits = name_hits(&tree.borrow(), scope, query.as_ref(), &lists, exclusions);
                let by_name = Some(Built::since(started, tree.borrow().structure_version()));
                ActiveSearch { scope, summary: matches_in(hits.len(), &scope_name), hits, contents: None, from_details: false, by_name }
            }
        };
        self.search = Some(active);
        self.flat_for_search();
        self.apply_search_filter(cx);
    }

    /// A search by name follows the tree: when something came or went (a
    /// scan, other programs), its matches are found again – not more often
    /// than ten times what that costs – and shown if they differ.
    pub(super) fn follow_tree_in_search(&mut self, tree: &SharedTree, cx: &mut Context<Self>) {
        let structure = tree.borrow().structure_version();
        let stale = self.search.as_ref().and_then(|s| s.by_name.as_ref()).is_some_and(|built| built.stale(structure));
        // A search typed meanwhile runs anyway.
        if !stale || self.pending_search.is_some() {
            return;
        }
        let started = std::time::Instant::now();
        let (options, exclusions) = self.search_options(cx);
        let lists = self.search_bar.read(cx).lists();
        let Ok(query) = Query::new(&options) else { return };
        let Some(active) = &mut self.search else { return };
        if query.is_none() && lists.is_empty() {
            return;
        }
        if let Some(moved) = tree.whole().moved(active.scope) {
            active.scope = moved;
        }
        let hits = name_hits(&tree.borrow(), active.scope, query.as_ref(), &lists, &exclusions);
        active.by_name = Some(Built::since(started, structure));
        if hits != active.hits {
            active.summary = matches_in(hits.len(), tree.borrow().display_name(active.scope));
            active.hits = hits;
            self.apply_search_filter(cx);
        }
    }

    /// Restrict the tree and the lists to the matches (search or a list from
    /// the details panel); the active list shows them flat in "Flat" mode.
    pub(super) fn apply_search_filter(&mut self, cx: &mut Context<Self>) {
        let (Some(tree), Some(active)) = (self.tree.clone(), &self.search) else { return };
        let visible = Rc::new(search::with_ancestors(&tree.borrow(), &active.hits));
        // What of the matches each folder holds: the tree and the lists show
        // those sizes and counts.
        let matched = Rc::new(search::matched_below(&tree.borrow(), &active.hits));
        self.folders.update(cx, |f, cx| f.set_filter(Some(visible.clone()), Some(matched.clone()), cx));
        let matches = crate::model::Matches { hits: Rc::new(active.hits.iter().copied().collect()), matched: matched.clone() };
        self.treemap.update(cx, |t, cx| t.set_matches(Some(matches.clone()), cx));
        self.details.update(cx, |d, cx| d.set_matches(Some(matches), cx));
        for view in &self.views {
            let (visible, matched) = (visible.clone(), matched.clone());
            view.table.update(cx, |t, cx| {
                t.delegate_mut().set_matched(Some(matched));
                t.delegate_mut().set_filter(Some(visible));
                cx.notify();
            });
        }
        self.refresh_list(self.active, cx);
        cx.notify();
    }

    pub(super) fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.pending_search = None;
        if std::mem::take(&mut self.flat_by_search) {
            self.flat = false;
        }
        let current = self.current;
        self.folders.update(cx, |f, cx| f.set_filter(None, None, cx));
        self.treemap.update(cx, |t, cx| t.set_matches(None, cx));
        self.details.update(cx, |d, cx| d.set_matches(None, cx));
        for (ix, view) in self.views.iter().enumerate() {
            let is_active = ix == self.active;
            view.table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_filter(None);
                list.set_matched(None);
                // Other lists that showed matches flat go back to the folder.
                if !is_active && matches!(list.mode(), ListMode::Flat(_)) {
                    list.set_mode(ListMode::Folder(current));
                    t.refresh(cx);
                }
                cx.notify();
            });
        }
        self.refresh_list(self.active, cx);
        cx.notify();
    }

    /// Whether a search, a chip, a list from the details panel or the
    /// exclusions restrict what is shown.
    pub(super) fn filters_on(&self, cx: &App) -> bool {
        self.search_bar.read(cx).is_set(cx) || self.search.is_some() || self.exclusion_editor.read(cx).is_active()
    }

    /// [Esc]: the search and all filters off, put aside; [Esc] again (with
    /// none set meanwhile) brings them back, the search where it was.
    pub(super) fn toggle_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filters_on(cx) {
            let search = self.search.as_ref();
            self.parked = Some(Parked {
                search: self.search_bar.read(cx).snapshot(cx),
                exclusions_on: self.exclusion_editor.read(cx).is_active(),
                scope: search.filter(|s| !s.from_details).map(|s| s.scope),
                details: search.filter(|s| s.from_details).map(|s| (s.scope, s.hits.clone(), s.summary.clone())),
            });
            self.search_bar.update(cx, |bar, cx| bar.clear(window, cx));
            // Off, but kept as they are.
            self.exclusion_editor.update(cx, |e, cx| e.restore_active(false, cx));
            let (_, exclusions) = self.search_options(cx);
            self.apply_exclusions(exclusions, cx);
            self.clear_search(cx);
            self.message = Some(tr!("Search and filters off – Esc turns them on again").into());
        } else if let Some(parked) = self.parked.take() {
            self.search_bar.update(cx, |bar, cx| bar.restore(parked.search, window, cx));
            if parked.exclusions_on {
                self.exclusion_editor.update(cx, |e, cx| e.restore_active(true, cx));
            }
            let tree_has = |node: NodeId| self.tree.as_ref().is_some_and(|t| !t.borrow().node(node).removed);
            match parked.details.filter(|(scope, ..)| tree_has(*scope)) {
                Some((scope, hits, summary)) => {
                    self.search = Some(ActiveSearch { scope, hits, contents: None, summary, from_details: true, by_name: None });
                    self.flat_for_search();
                    let (_, exclusions) = self.search_options(cx);
                    self.apply_exclusions(exclusions, cx);
                    self.apply_search_filter(cx);
                }
                None => {
                    if let Some(scope) = parked.scope.filter(|&s| tree_has(s)) {
                        self.search = Some(ActiveSearch { scope, hits: Vec::new(), contents: None, summary: String::new(), from_details: false, by_name: None });
                    }
                    // Also the exclusions alone (no search: none runs).
                    self.refresh_filters(cx);
                }
            }
            self.message = Some(tr!("Search and filters on again").into());
        }
        cx.notify();
    }

    pub(super) fn reset_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_bar.update(cx, |bar, cx| bar.clear(window, cx));
        // Emits Changed, which runs the (now empty) search.
        self.exclusion_editor.update(cx, |e, cx| e.clear(window, cx));
    }

    /// The group dialog saved: chips of groups that are gone leave the
    /// search field; the search runs again with what the others hold now.
    pub(super) fn groups_changed(&mut self, cx: &mut Context<Self>) {
        self.search_bar.update(cx, |bar, cx| bar.drop_gone_groups(cx));
        // Groups among the exclusions leave out what they hold now.
        self.exclusion_editor.update(cx, |e, cx| e.groups_changed(cx));
        self.refresh_filters(cx);
        cx.notify();
    }

    /// The dialog for one's own search groups.
    pub(super) fn manage_groups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        crate::group_dialog::open(
            window,
            cx,
            Rc::new(move |_, cx| {
                weak.update(cx, |this, cx| this.groups_changed(cx)).ok();
            }),
        );
    }

    /// An option of the search switched: searched again if there is a
    /// search, or something to search for.
    pub(super) fn toggle_flag(&mut self, flag: fn(&mut SearchFlags) -> &mut bool, cx: &mut Context<Self>) {
        self.search_bar.update(cx, |bar, cx| bar.toggle_flag(flag, cx));
        if self.search.is_some() || self.search_bar.read(cx).has_text(cx) {
            self.refresh_filters(cx);
        }
        cx.notify();
    }

    /// Details or tiles, in the active Files panel: remembered for its folder.
    pub(super) fn set_tiles(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(table) = self.table().cloned() {
            table.update(cx, |t, cx| {
                t.delegate_mut().choose_tiles(on);
                cx.notify();
            });
        }
        self.refresh_views(cx);
    }

    /// Whether the active Files panel shows tiles.
    pub(super) fn shows_tiles(&self, cx: &App) -> bool {
        self.table().is_some_and(|t| t.read(cx).delegate().shows_tiles())
    }

    pub(super) fn refresh_views(&mut self, cx: &mut Context<Self>) {
        for view in &self.views {
            view.panel.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Entries dragged past the window's edge, the left button held: Windows'
    /// own drag and drop takes over, so they can be dropped in Explorer, on
    /// the desktop or in any program (gpui does this itself on macOS).
    /// Dropped back on the window, they arrive as files from outside.
    pub(super) fn drag_past_edge(&mut self, event: &DragMoveEvent<DragEntries>, window: &mut Window, cx: &mut Context<Self>) {
        let mouse = &event.event;
        if mouse.pressed_button != Some(MouseButton::Left) || Bounds::new(Point::default(), window.viewport_size()).contains(&mouse.position)
        {
            return;
        }
        let paths: Vec<PathBuf> = event.drag(cx).paths.iter().map(|(path, _)| path.clone()).collect();
        if paths.is_empty() {
            return;
        }
        cx.stop_active_drag(window);
        let handle = explorer_menu::window_handle(window);
        // Windows' drag runs a message loop of its own until the button is
        // let go: not inside this update, or the window's messages (painting,
        // dropping back on it) could not get through meanwhile.
        cx.spawn(async move |_, _| system_drag(&paths, handle)).detach();
    }

    pub(super) fn toggle_grouping(&mut self, cx: &mut Context<Self>) {
        if let Some(table) = self.table().cloned() {
            table.update(cx, |t, cx| {
                let grouped = !t.delegate().is_grouped();
                t.delegate_mut().choose_grouped(grouped);
                t.refresh(cx);
                cx.notify();
            });
        }
    }
}

/// The matches by name of `query` in `scope` – without one, what the
/// `lists` hold –, only what is on the lists (if any), and nothing that
/// `exclusions` leave out.
fn name_hits(tree: &TreeView, scope: NodeId, query: Option<&Query>, lists: &[String], exclusions: &Exclusions) -> Vec<NodeId> {
    let listed = (!lists.is_empty()).then(|| crate::marks::members(tree, scope, lists));
    match query {
        Some(query) => {
            let mut hits = search::find_by_name(tree, scope, query, exclusions, usize::MAX);
            if let Some(listed) = &listed {
                hits.retain(|h| listed.contains(h));
            }
            hits
        }
        // Only lists: what they hold, but what is left out.
        None => {
            let mut hits: Vec<NodeId> = listed
                .iter()
                .flatten()
                .copied()
                .filter(|&n| {
                    let node = tree.node(n);
                    !tree.ancestors_and_self(n).any(|a| tree.node(a).hidden || tree.node(a).removed)
                        && !exclusions.excludes_node(n, tree.name(n), node.is_dir(), node.size)
                })
                .collect();
            hits.sort_unstable();
            hits
        }
    }
}

fn matches_in(n: usize, folder: &str) -> String {
    trn!(n, "{n} match in {folder}", "{n} matches in {folder}", folder = folder)
}
