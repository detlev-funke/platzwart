//! The search: the search line and its chips, running it, showing and leaving the results.

use super::*;

impl Platzwart {
    pub(super) fn schedule_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_search = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            this.update(cx, |this, cx| this.run_search(cx)).ok();
        }));
    }

    pub(super) fn search_options(&self, cx: &App) -> (SearchOptions, Exclusions) {
        let (extensions, folders) = search_chips::filters(&self.search_chips);
        let terms = if self.search_expanded {
            self.search_terms.read(cx).values(cx)
        } else {
            vec![self.search_line.read(cx).value().to_string()]
        };
        let options = SearchOptions {
            terms,
            regex: self.flags.regex,
            case_sensitive: self.flags.case_sensitive,
            whole_word: self.flags.whole_word,
            contents: self.flags.contents,
            extensions,
            folders,
        };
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
        self.tick(cx);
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
        self.run_search(cx);
        self.exclusions_cost = Some((std::time::Instant::now(), started.elapsed()));
    }

    pub(super) fn run_search(&mut self, cx: &mut Context<Self>) {
        self.pending_search = None;
        let Some(tree) = self.tree.clone() else { return };
        let (options, exclusions) = self.search_options(cx);
        self.apply_exclusions(exclusions.clone(), cx);
        // `&1` in the search: only the files on those lists.
        let lists = search_chips::lists(&self.search_chips);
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
        let listed = (!lists.is_empty()).then(|| crate::marks::members(&tree.borrow(), scope, &lists));
        let on_lists = |node: NodeId| listed.as_ref().is_none_or(|l| l.contains(&node));

        // Contents only with terms; chips alone are a matter of names.
        let active = match &query {
            Some(query) if options.contents && query.has_terms() => {
                let files: Vec<_> = search::files_below(&tree.borrow(), scope, &exclusions)
                    .into_iter()
                    .filter(|(node, path)| on_lists(*node) && query.accepts_path(path))
                    .collect();
                let summary =
                    trn!(files.len(), "Searching {n} file in {folder} …", "Searching {n} files in {folder} …", folder = scope_name);
                ActiveSearch { scope, hits: Vec::new(), contents: Some(search::search_contents(files, query, content_memory::cache(cx))), summary, from_details: false }
            }
            Some(query) => {
                let mut hits = search::find_by_name(&tree.borrow(), scope, query, &exclusions, usize::MAX);
                hits.retain(|&h| on_lists(h));
                let summary = trn!(hits.len(), "{n} match in {folder}", "{n} matches in {folder}", folder = scope_name);
                ActiveSearch { scope, hits, contents: None, summary, from_details: false }
            }
            // Only lists: what they hold, but what is left out.
            None => {
                let tree = tree.borrow();
                let mut hits: Vec<NodeId> = listed.iter().flatten().copied().filter(|&n| {
                    let node = tree.node(n);
                    !tree.ancestors_and_self(n).any(|a| tree.node(a).hidden || tree.node(a).removed)
                        && !exclusions.excludes_node(n, tree.name(n), node.is_dir(), node.size)
                }).collect();
                hits.sort_unstable();
                let summary = trn!(hits.len(), "{n} match in {folder}", "{n} matches in {folder}", folder = scope_name);
                ActiveSearch { scope, hits, contents: None, summary, from_details: false }
            }
        };
        self.search = Some(active);
        // Matches are expected as one list: "Flat" goes on for the search
        // (and off again when it is cleared, unless switched by hand).
        if !self.flat {
            self.flat = true;
            self.flat_by_search = true;
        }
        self.apply_search_filter(cx);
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
        let typed = if self.search_expanded {
            let (terms, typed) = self.search_terms.read(cx).state(cx);
            !terms.is_empty() || !typed.is_empty()
        } else {
            !self.search_line.read(cx).value().is_empty()
        };
        typed || !self.search_chips.is_empty() || self.search.is_some() || self.exclusion_editor.read(cx).is_active()
    }

    /// [Esc]: the search and all filters off, put aside; [Esc] again (with
    /// none set meanwhile) brings them back, the search where it was.
    pub(super) fn toggle_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filters_on(cx) {
            let (terms, typed) = self.search_terms.read(cx).state(cx);
            let search = self.search.as_ref();
            self.parked = Some(Parked {
                line: self.search_line.read(cx).value().to_string(),
                terms,
                typed,
                chips: std::mem::take(&mut self.search_chips),
                exclusions_on: self.exclusion_editor.read(cx).is_active(),
                scope: search.filter(|s| !s.from_details).map(|s| s.scope),
                details: search.filter(|s| s.from_details).map(|s| (s.scope, s.hits.clone(), s.summary.clone())),
            });
            self.search_line.update(cx, |input, cx| input.set_value("", window, cx));
            self.search_terms.update(cx, |terms, cx| terms.clear(window, cx));
            // Off, but kept as they are.
            self.exclusion_editor.update(cx, |e, cx| e.restore_active(false, cx));
            let (_, exclusions) = self.search_options(cx);
            self.apply_exclusions(exclusions, cx);
            self.clear_search(cx);
            self.message = Some(tr!("Search and filters off – Esc turns them on again").into());
        } else if let Some(parked) = self.parked.take() {
            self.search_line.update(cx, |input, cx| input.set_value(parked.line, window, cx));
            self.search_terms.update(cx, |terms, cx| terms.restore(parked.terms, &parked.typed, window, cx));
            self.search_chips = parked.chips;
            if parked.exclusions_on {
                self.exclusion_editor.update(cx, |e, cx| e.restore_active(true, cx));
            }
            let tree_has = |node: NodeId| self.tree.as_ref().is_some_and(|t| !t.borrow().node(node).removed);
            match parked.details.filter(|(scope, ..)| tree_has(*scope)) {
                Some((scope, hits, summary)) => {
                    self.search = Some(ActiveSearch { scope, hits, contents: None, summary, from_details: true });
                    if !self.flat {
                        self.flat = true;
                        self.flat_by_search = true;
                    }
                    let (_, exclusions) = self.search_options(cx);
                    self.apply_exclusions(exclusions, cx);
                    self.apply_search_filter(cx);
                }
                None => {
                    if let Some(scope) = parked.scope.filter(|&s| tree_has(s)) {
                        self.search = Some(ActiveSearch { scope, hits: Vec::new(), contents: None, summary: String::new(), from_details: false });
                    }
                    // Also the exclusions alone (no search: none runs).
                    self.run_search(cx);
                }
            }
            self.message = Some(tr!("Search and filters on again").into());
        }
        cx.notify();
    }

    pub(super) fn reset_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_chips.clear();
        self.search_line.update(cx, |i, cx| i.set_value("", window, cx));
        self.search_terms.update(cx, |t, cx| t.clear(window, cx));
        // Emits Changed, which runs the (now empty) search.
        self.exclusion_editor.update(cx, |e, cx| e.clear(window, cx));
    }

    /// Finished words of the search field that are chips (`*.pdf`,
    /// `folder/`, `@code`) leave the text and become chips.
    pub(super) fn take_chips(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.search_line.read(cx).value().to_string();
        let (chips, rest) = search_chips::take_chips(&text, all);
        if chips.is_empty() {
            return;
        }
        self.put_chips(chips, cx);
        self.search_line.update(cx, |input, cx| input.set_value(rest, window, cx));
    }

    /// Typed chips join the field – switched on, if they are there already.
    pub(super) fn put_chips(&mut self, chips: Vec<ChipKind>, cx: &mut Context<Self>) {
        if chips.is_empty() {
            return;
        }
        for kind in chips {
            match self.search_chips.iter_mut().find(|c| c.kind == kind) {
                Some(chip) => chip.on = true,
                None => self.search_chips.push(Chip { kind, on: true }),
            }
        }
        cx.notify();
    }

    pub(super) fn add_chip(&mut self, kind: ChipKind, cx: &mut Context<Self>) {
        self.put_chips(vec![kind], cx);
        self.run_search(cx);
    }

    /// Asks for a name, then saves the switched-on chips as a group of one's
    /// own; in the field, the group's chip takes their place.
    pub(super) fn ask_group_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Name of the group")));
        let weak = cx.entity().downgrade();
        // Without a name the dialog stays.
        let save = {
            let input = input.clone();
            move |window: &mut Window, cx: &mut App| {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() {
                    return;
                }
                weak.update(cx, |this, cx| this.save_group(&name, cx)).ok();
                window.close_dialog(cx);
            }
        };
        let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::checked(tr!("Save"), Kind::Plain, save)], 1, cx);
        let saved: Vec<String> = self.search_chips.iter().filter(|c| c.on).map(|c| c.kind.label()).collect();
        let saved = saved.join(", ");
        let dialog_input = input.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title(tr!("Save as group"))
                .w(px(440.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&dialog_input))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(saved.clone())),
                )
                .choices(&choices, window, cx)
        });
        window.focus(&input.focus_handle(cx), cx);
    }

    pub(super) fn save_group(&mut self, name: &str, cx: &mut Context<Self>) {
        let on: Vec<ChipKind> = self.search_chips.iter().filter(|c| c.on).map(|c| c.kind.clone()).collect();
        let Some(group) = search_chips::save_group(name, &on) else { return };
        let at = self.search_chips.iter().position(|c| c.on).unwrap_or(0);
        self.search_chips.retain(|c| !c.on && c.kind != group);
        self.search_chips.insert(at.min(self.search_chips.len()), Chip { kind: group, on: true });
        self.run_search(cx);
        cx.notify();
    }

    /// The group dialog saved: chips of groups that are gone leave the
    /// search field; the search runs again with what the others hold now.
    pub(super) fn groups_changed(&mut self, cx: &mut Context<Self>) {
        let names: Vec<String> = search_chips::own_groups().into_iter().map(|g| g.name).collect();
        self.search_chips.retain(|c| !matches!(&c.kind, ChipKind::Own(name) if !names.contains(name)));
        // Groups among the exclusions leave out what they hold now.
        self.exclusion_editor.update(cx, |e, cx| e.groups_changed(cx));
        self.run_search(cx);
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

    pub(super) fn toggle_chip(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(chip) = self.search_chips.get_mut(ix) {
            chip.on = !chip.on;
            self.run_search(cx);
            cx.notify();
        }
    }

    pub(super) fn remove_chip(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.search_chips.len() {
            self.search_chips.remove(ix);
            self.run_search(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_flag(&mut self, flag: fn(&mut SearchFlags) -> &mut bool, cx: &mut Context<Self>) {
        let value = flag(&mut self.flags);
        *value = !*value;
        if self.search.is_some() || !self.search_line.read(cx).value().trim().is_empty() {
            self.run_search(cx);
        }
        cx.notify();
    }

    /// A list pasted into the search line (on lines of their own or between
    /// tabs) opens the search terms, one term per part – the single line
    /// would glue them together. Spaces alone stay: the line is one term.
    pub(super) fn paste_into_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !text.trim().contains(['\n', '\r', '\t']) || search_chips::pasted_parts(text, false).len() < 2 {
            return false;
        }
        if !self.search_expanded {
            self.toggle_expanded(window, cx);
        }
        self.search_terms.update(cx, |terms, cx| terms.paste(text, cx))
    }

    pub(super) fn toggle_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_expanded = !self.search_expanded;
        if self.search_expanded {
            // The single line's text goes over to the terms.
            let line = self.search_line.read(cx).value().to_string();
            self.search_terms.update(cx, |t, cx| {
                t.take_over(&line, window, cx);
                t.focus(window, cx);
            });
            self.search_line.update(cx, |t, cx| t.set_value("", window, cx));
        } else {
            let first = self.search_terms.read(cx).first(cx);
            self.search_line.update(cx, |t, cx| t.set_value(first, window, cx));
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
