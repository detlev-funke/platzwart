//! The search: running what the search field (`crate::search_bar`) asks
//! for, showing the matches and leaving them; [Esc] putting it all aside.

use super::*;
use super::seeking::Leaving;

impl Platzwart {
    pub(super) fn schedule_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_search = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            this.update(cx, |this, cx| this.refresh_filters(cx)).ok();
        }));
    }

    /// What the search field asks for, and what the exclusions leave out as
    /// the editor has them.
    pub(super) fn search_options(&self, cx: &App) -> (SearchOptions, Leaving) {
        let options = self.search_bar.read(cx).options(cx);
        let editor = self.exclusion_editor.read(cx);
        (options, Leaving { exclusions: editor.exclusions().clone(), lists: editor.lists() })
    }

    /// Hides what the exclusions leave out everywhere and leaves it out of
    /// all sizes. That goes through the whole tree: a thread works it out,
    /// the window shows what it showed until then (see `count_exclusions`).
    pub(super) fn apply_exclusions(&mut self, leaving: Leaving, cx: &mut Context<Self>) {
        // Lists among them: the files on them may have changed.
        if leaving.lists.is_empty() && self.leaving == leaving {
            return;
        }
        self.leaving = leaving;
        self.count_exclusions(cx);
    }

    /// Has a thread work out what the exclusions asked for leave out, for
    /// this window's lens: one at a time – asked for meanwhile, the newest
    /// once it is done. Meanwhile the tree takes in nothing (see
    /// `Index::pause`): what is worked out still fits it then.
    pub(super) fn count_exclusions(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &mut self.exclusions_job {
            job.again = true;
            return;
        }
        let Some(tree) = self.tree.clone() else { return };
        let leaving = self.leaving.clone();
        let paused = self.index.read(cx).pause();
        let (handle, key) = (tree.handle(), tree.key());
        let work = cx.background_executor().spawn(async move {
            let whole = handle.whole();
            let exclusions = leaving.resolve(&whole.view(handle.lens()));
            let counted = whole.count_without(Some(&exclusions));
            (exclusions, counted)
        });
        let task = cx.spawn(async move |this, cx| {
            let (exclusions, counted) = work.await;
            this.update(cx, |this, cx| this.counted_exclusions(key, exclusions, counted, cx)).ok();
        });
        self.exclusions_job = Some(seeking::ExclusionsJob { again: false, refilter: false, _paused: paused, _task: task });
    }

    /// What a thread worked out for the exclusions: into the window's lens,
    /// if it still fits the tree – else (an own change came between, a new
    /// tree) worked out once more.
    fn counted_exclusions(&mut self, key: (usize, LensId), exclusions: Exclusions, counted: platzwart_core::Counted, cx: &mut Context<Self>) {
        let Some(seeking::ExclusionsJob { again, refilter, .. }) = self.exclusions_job.take() else { return };
        let Some(tree) = self.tree.clone() else { return };
        let taken = tree.key() == key && tree.take_counted(counted);
        if taken {
            self.exclusions = (!exclusions.is_empty()).then(|| Rc::new(exclusions));
            self.pull_tree_changes(cx);
        }
        if refilter {
            self.refresh_filters(cx);
        } else if again || !taken {
            self.count_exclusions(cx);
        }
        cx.notify();
    }

    /// The exclusions changed (also many times a second while the size
    /// slider is dragged): applied at once – or, while a thread works out
    /// those before, once it is done, with the newest; in between the
    /// slider moves freely.
    pub(super) fn exclusions_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &mut self.exclusions_job {
            job.refilter = true;
            return;
        }
        self.refresh_filters(cx);
    }

    /// Everything that filters what is shown, applied anew: the exclusions
    /// (the editor's), then the search (the search field's).
    pub(super) fn refresh_filters(&mut self, cx: &mut Context<Self>) {
        let (options, leaving) = self.search_options(cx);
        self.apply_exclusions(leaving.clone(), cx);
        self.run_query(options, &leaving, cx);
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
    fn run_query(&mut self, options: SearchOptions, exclusions: &Leaving, cx: &mut Context<Self>) {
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
        // What was shown stays until the matches come (a thread finds them).
        let summary = tr!("Searching {folder} …", folder = scope_name);
        let mut active = ActiveSearch { scope, hits: Vec::new(), contents: None, summary, from_details: false, by_name: None, reading: None, shown: false };
        // Contents only with terms; chips alone are a matter of names.
        let seek = match query {
            Some(query) if options.contents && query.has_terms() => {
                active.reading = Some(query.clone());
                seeking::Seek::Files { scope, query, lists, exclusions: exclusions.clone() }
            }
            query => {
                active.by_name = Some(seeking::ByName { query: query.clone(), lists: lists.clone(), exclusions: exclusions.clone(), found: None });
                seeking::Seek::Name { scope, query, lists, exclusions: exclusions.clone(), before: None }
            }
        };
        self.search = Some(active);
        self.flat_for_search();
        self.seek(seek, cx);
        cx.notify();
    }

    /// A search by name follows the tree: when something came or went (a
    /// scan, other programs), its matches are brought up to date – on a
    /// thread, not more often than ten times what that cost – and shown if
    /// they differ.
    pub(super) fn follow_tree_in_search(&mut self, tree: &SharedTree, cx: &mut Context<Self>) {
        let structure = tree.borrow().structure_version();
        // A search typed meanwhile runs anyway.
        if self.pending_search.is_some() {
            return;
        }
        let Some(active) = &mut self.search else { return };
        let stale = active.by_name.as_ref().and_then(|b| b.found.as_ref()).is_some_and(|(_, built)| built.stale(structure));
        if !stale {
            return;
        }
        if let Some(moved) = tree.whole().moved(active.scope) {
            active.scope = moved;
        }
        self.seek_matches(cx);
    }

    pub(super) fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.pending_search = None;
        self.stop_seeking();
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
                } else if !is_active {
                    list.rebuild();
                }
                cx.notify();
            });
        }
        self.rebuild_list(self.active, cx);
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
            self.parked = Some(self.filters_now(cx));
            self.search_bar.update(cx, |bar, cx| bar.clear(window, cx));
            // Off, but kept as they are.
            self.exclusion_editor.update(cx, |e, cx| e.restore_active(false, cx));
            let (_, exclusions) = self.search_options(cx);
            self.apply_exclusions(exclusions, cx);
            self.clear_search(cx);
            self.message = Some(tr!("Search and filters off – Esc turns them on again").into());
        } else if let Some(parked) = self.parked.take() {
            self.put_back(parked, window, cx);
            self.message = Some(tr!("Search and filters on again").into());
        }
        cx.notify();
    }

    /// The search and the filters as they are now: what [Esc] puts aside,
    /// what a step of the history keeps.
    pub(super) fn filters_now(&self, cx: &App) -> Parked {
        let search = self.search.as_ref();
        Parked {
            search: self.search_bar.read(cx).snapshot(cx),
            exclusions_on: self.exclusion_editor.read(cx).is_active(),
            scope: search.filter(|s| !s.from_details).map(|s| s.scope),
            details: search.filter(|s| s.from_details).map(|s| (s.scope, s.hits.clone(), s.summary.clone())),
        }
    }

    /// Puts the search and the filters `parked` holds in place of those
    /// there are: the search runs again where it ran, a list from the
    /// details panel shows its files again – where those folders are still
    /// there.
    pub(super) fn put_back(&mut self, parked: Parked, window: &mut Window, cx: &mut Context<Self>) {
        // The search there is ends first: its matches are not shown meanwhile.
        if self.search.is_some() {
            self.clear_search(cx);
        }
        self.search_bar.update(cx, |bar, cx| bar.restore(parked.search, window, cx));
        self.exclusion_editor.update(cx, |e, cx| e.restore_active(parked.exclusions_on, cx));
        let tree_has = |node: NodeId| self.tree.as_ref().is_some_and(|t| !t.borrow().node(node).removed);
        match parked.details.filter(|(scope, ..)| tree_has(*scope)) {
            Some((scope, hits, summary)) => {
                self.search = Some(ActiveSearch { scope, hits, contents: None, summary, from_details: true, by_name: None, reading: None, shown: false });
                self.flat_for_search();
                let (_, exclusions) = self.search_options(cx);
                self.apply_exclusions(exclusions, cx);
                self.apply_search_filter(cx);
            }
            None => {
                self.search = parked.scope.filter(|&s| tree_has(s)).map(|scope| ActiveSearch {
                    scope,
                    hits: Vec::new(),
                    contents: None,
                    summary: String::new(),
                    from_details: false,
                    by_name: None,
                    reading: None,
                    shown: false,
                });
                // Also the exclusions alone (no search: none runs).
                self.refresh_filters(cx);
            }
        }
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
    /// the desktop or in any program – on Linux under X11 the shell's XDND
    /// (gpui does this itself on macOS and under Wayland: there this one
    /// stays out of the way, it sees the move first). Dropped back on the
    /// window, they arrive as files from outside. On Windows the right
    /// button's drag goes on too (see `right_drag`): where it is dropped
    /// asks what to do – Explorer, or this window again.
    pub(super) fn drag_past_edge(&mut self, event: &DragMoveEvent<DragEntries>, window: &mut Window, cx: &mut Context<Self>) {
        if cfg!(target_os = "linux") && cx.compositor_name() != "X11" {
            return;
        }
        let mouse = &event.event;
        let button = mouse.pressed_button == Some(MouseButton::Left) || (cfg!(windows) && mouse.pressed_button == Some(MouseButton::Right));
        if !button || Bounds::new(Point::default(), window.viewport_size()).contains(&mouse.position) {
            return;
        }
        let paths: Vec<PathBuf> = event.drag(cx).paths().iter().map(|(path, _)| path.clone()).collect();
        if paths.is_empty() {
            return;
        }
        cx.stop_active_drag(window);
        crate::right_drag::handed_on();
        let handle = explorer_menu::window_handle(window);
        // Windows' drag runs a message loop of its own until the button is
        // let go: not inside this update, or the window's messages (painting,
        // dropping back on it) could not get through meanwhile. On Linux the
        // drag goes to a thread of its own.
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
