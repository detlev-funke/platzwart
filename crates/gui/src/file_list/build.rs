//! Building the list: which entries, in which order, in which groups. A
//! long one is built on a thread – meanwhile the list shows what it showed
//! (or nothing, if it shows another place now), then the new one.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::table::TableState;
use gpui_kit::{AsyncApp, BackgroundExecutor, Context, Task, WeakEntity};
use platzwart_core::search::Matched;
use platzwart_core::{NodeId, TreeView};

use super::{Col, FileList, Flat, ListMode, Place, Row, SortOrder, filter_value, size_counted, sort_rows};
use crate::model::{self, DateGroup};
use crate::photos;

/// From this many entries on, a list is built on a thread: below, it takes
/// about a millisecond – sooner than a thread would bring it, and the list
/// would stand empty meanwhile when it shows another place.
pub(super) const THREAD_FROM: usize = 2_000;

/// All a list is built from – it goes to a thread with it.
#[derive(Clone)]
pub(super) struct Recipe {
    mode: ListMode,
    filter: Option<Arc<HashSet<NodeId>>>,
    matched: Option<Arc<HashMap<NodeId, Matched>>>,
    value_filters: HashMap<Col, HashSet<String>>,
    sort: SortOrder,
    grouped: bool,
    collapsed: HashSet<DateGroup>,
}

/// A list built.
pub(super) struct Made {
    /// In display order (also those in folded groups).
    entries: Vec<NodeId>,
    /// Before the value filters (for the counts in their menus).
    unfiltered: Vec<NodeId>,
    rows: Vec<Row>,
    /// Where each entry is, to look up.
    places: HashMap<NodeId, Place>,
    /// The photos among them to be read (with their modification times).
    photos_wanted: Vec<(std::path::PathBuf, i64)>,
    cost: Duration,
}

impl Recipe {
    /// About how many entries the list will have – quickly told.
    fn size(&self, tree: &TreeView) -> usize {
        match &self.mode {
            ListMode::Folder(id) => tree.node(*id).children().len(),
            ListMode::Flat(Flat::Below(id)) => tree.node(*id).files as usize,
            ListMode::Flat(Flat::Given(hits, _)) => hits.len(),
        }
    }

    /// The same list, if maybe from other matches or a changed tree: one
    /// built for the one stands in for the other until that is built.
    fn arranged_as(&self, other: &Recipe) -> bool {
        self.mode.same_place(&other.mode)
            && self.sort == other.sort
            && self.grouped == other.grouped
            && self.collapsed == other.collapsed
            && self.value_filters == other.value_filters
    }

    /// Builds the list (on a thread or not).
    fn make(&self, tree: &TreeView) -> Made {
        let started = Instant::now();
        let matched = self.matched.as_deref();
        let mut entries: Vec<NodeId> = match &self.mode {
            ListMode::Folder(id) => {
                let filter = self.filter.as_deref();
                tree.live_children(*id).filter(|c| filter.is_none_or(|f| f.contains(c))).collect()
            }
            ListMode::Flat(Flat::Below(id)) => files_below(tree, *id),
            ListMode::Flat(Flat::Given(hits, under)) => given_below(tree, hits, *under),
        };
        let unfiltered = entries.clone();
        if !self.value_filters.is_empty() {
            entries.retain(|&n| self.value_filters.iter().all(|(&col, allowed)| allowed.contains(&filter_value(tree, n, col, matched))));
        }
        // Sorted by what photos tell: all of them are to be read (what is
        // known sorts now; the window asks for the others, see `take`).
        // Filtered by what they tell: all before the filter (one not read
        // yet is left out until it is).
        let mut photos_wanted = Vec::new();
        let filtered_by_photos = self.value_filters.keys().any(|col| col.is_photo());
        if self.sort.col.is_photo() || filtered_by_photos {
            for &node in if filtered_by_photos { &unfiltered } else { &entries } {
                let (path, modified) = (tree.path(node), tree.node(node).modified);
                if photos::unknown(&path, modified) {
                    photos_wanted.push((path, modified));
                }
            }
        }
        sort_rows(tree, &mut entries, self.sort, matched);

        let mut rows = Vec::with_capacity(entries.len());
        if self.grouped {
            let today = chrono::Local::now().date_naive();
            let groups: HashMap<NodeId, DateGroup> = entries.iter().map(|&n| (n, DateGroup::of(model::recency(tree, n), today))).collect();
            // Stable: keeps the sort order inside each group.
            entries.sort_by_key(|n| groups[n]);
            if self.sort.col == Col::Modified && !self.sort.descending {
                // Oldest first: groups in reverse, "Unknown" stays last.
                entries.sort_by_key(|n| std::cmp::Reverse(groups[n] as u8 % DateGroup::Unknown as u8));
            }
            let mut start = 0;
            while start < entries.len() {
                let group = groups[&entries[start]];
                let end = start + entries[start..].iter().take_while(|n| groups[n] == group).count();
                let members = &entries[start..end];
                let size = members.iter().map(|&n| size_counted(tree, n, matched)).sum();
                rows.push(Row::Group { group, count: members.len(), size });
                if !self.collapsed.contains(&group) {
                    rows.extend(members.iter().map(|&n| Row::Entry(n)));
                }
                start = end;
            }
        } else {
            rows.extend(entries.iter().map(|&n| Row::Entry(n)));
        }
        let mut places: HashMap<NodeId, Place> = entries.iter().enumerate().map(|(entry, &n)| (n, Place { entry, row: None })).collect();
        for (ix, row) in rows.iter().enumerate() {
            if let Row::Entry(n) = row
                && let Some(place) = places.get_mut(n)
            {
                place.row = Some(ix);
            }
        }
        Made { entries, unfiltered, rows, places, photos_wanted, cost: started.elapsed() }
    }
}

/// Every file below folder `id`.
fn files_below(tree: &TreeView, id: NodeId) -> Vec<NodeId> {
    let mut files = Vec::new();
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        for child in tree.live_children(id) {
            if tree.node(child).is_dir() {
                stack.push(child);
            } else {
                files.push(child);
            }
        }
    }
    files
}

/// Those of `hits` below folder `under` – where they are now (moved when
/// their folder was listed anew), and not removed or left out since.
fn given_below(tree: &TreeView, hits: &[NodeId], under: NodeId) -> Vec<NodeId> {
    let everywhere = under == tree.root();
    hits.iter()
        .map(|&n| tree.moved(n).unwrap_or(n))
        .filter(|&n| {
            let mut below = everywhere;
            for a in tree.ancestors_and_self(n) {
                let node = tree.node(a);
                if node.removed || node.hidden {
                    return false;
                }
                below |= a == under;
            }
            below
        })
        .collect()
}

/// Starts building on a thread and brings the list to its table.
#[derive(Clone)]
pub(super) struct Builder {
    executor: BackgroundExecutor,
    app: AsyncApp,
    table: WeakEntity<TableState<FileList>>,
}

/// A list being built on a thread.
pub(super) struct Building {
    id: u64,
    recipe: Recipe,
    /// Asked for again meanwhile – the same list, from a changed tree or
    /// other matches: built anew once this one is done.
    again: bool,
    _task: Task<()>,
}

impl FileList {
    /// Long lists are built on a thread from now on (without: here).
    pub fn build_on_threads(&mut self, cx: &mut Context<TableState<FileList>>) {
        self.builder = Some(Builder { executor: cx.background_executor().clone(), app: cx.to_async(), table: cx.weak_entity() });
    }

    /// Lists from `entries` entries on are built on a thread (tests).
    #[cfg(test)]
    pub fn build_on_threads_from(&mut self, entries: usize) {
        self.thread_from = entries;
    }

    /// Whether a list is being built on a thread.
    #[cfg(test)]
    pub fn is_building(&self) -> bool {
        self.building.is_some()
    }

    /// How many lists were built on threads so far (tests).
    #[cfg(test)]
    pub fn thread_builds(&self) -> u64 {
        self.builds
    }

    /// How long building the list took last time.
    pub fn build_cost(&self) -> Duration {
        self.cost
    }

    fn recipe(&self) -> Recipe {
        Recipe {
            mode: self.mode.clone(),
            filter: self.filter.clone(),
            matched: self.matched.clone(),
            value_filters: self.value_filters.clone(),
            sort: self.sort,
            grouped: self.grouped,
            collapsed: self.collapsed.clone(),
        }
    }

    /// Re-read the rows from the (possibly grown) tree, sorted and grouped;
    /// selected entries that are gone are dropped from the selection. A
    /// long list is built on a thread and comes later.
    pub fn rebuild(&mut self) {
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
        let Some(shared) = self.tree.clone() else {
            self.building = None;
            self.entries.clear();
            self.listed += 1;
            self.rows.clear();
            self.places = None;
            return;
        };
        let tree = shared.borrow();
        // Entries that moved when their folder was listed again (something
        // new came): the list, its selection and cursor go with them.
        let follow = |id: NodeId| tree.moved(id).unwrap_or(id);
        match &mut self.mode {
            ListMode::Folder(id) | ListMode::Flat(Flat::Below(id) | Flat::Given(_, id)) => *id = follow(*id),
        }
        if self.selection.iter().any(|&n| tree.moved(n).is_some()) {
            *self.selection = self.selection.iter().map(|&n| follow(n)).collect();
        }
        self.cursor = self.cursor.map(follow);
        self.anchor = self.anchor.map(follow);
        let recipe = self.recipe();
        // Sorted by what photos tell: as known now (a thread too).
        if recipe.sort.col.is_photo() || recipe.value_filters.keys().any(|col| col.is_photo()) {
            self.photo_generation = photos::generation();
        }
        if self.builder.is_none() || recipe.size(&tree) < self.thread_from {
            // What a thread builds is not wanted any more.
            self.building = None;
            let made = recipe.make(&tree);
            drop(tree);
            self.take(recipe, made);
            return;
        }
        self.keep_meanwhile(&tree, &recipe);
        drop(tree);
        if let Some(building) = &mut self.building
            && building.recipe.arranged_as(&recipe)
        {
            // Not dropped for a newer one: with a tree that keeps changing,
            // none would ever be done.
            building.again = true;
            return;
        }
        self.build_on_thread(recipe);
    }

    /// While a thread builds: what is shown stays – where they are now,
    /// without what went – if the list shows the same place; else nothing.
    fn keep_meanwhile(&mut self, tree: &TreeView, recipe: &Recipe) {
        if !self.made_from.as_ref().is_some_and(|made| made.mode.same_place(&recipe.mode)) {
            self.made_from = None;
            self.entries.clear();
            self.listed += 1;
            self.unfiltered.clear();
            self.rows.clear();
            self.places = None;
            return;
        }
        let follow = |id: NodeId| tree.moved(id).unwrap_or(id);
        self.drag = None;
        self.listed += 1;
        // Moved up where some went: looked for until the list is made.
        self.places = None;
        let entries = std::mem::take(&mut self.entries);
        self.entries = entries.into_iter().map(follow).filter(|&n| !tree.node(n).removed).collect();
        let rows = std::mem::take(&mut self.rows);
        self.rows = rows
            .into_iter()
            .filter_map(|row| match row {
                Row::Entry(n) => Some(follow(n)).filter(|&n| !tree.node(n).removed).map(Row::Entry),
                group => Some(group),
            })
            .collect();
    }

    fn build_on_thread(&mut self, recipe: Recipe) {
        let (Some(builder), Some(tree)) = (self.builder.clone(), self.tree.as_ref().map(|t| t.handle())) else { return };
        self.builds += 1;
        let id = self.builds;
        let wanted = recipe.clone();
        let work = builder.executor.spawn(async move { wanted.make(&tree.view()) });
        let table = builder.table;
        let task = builder.app.spawn(async move |cx| {
            let made = work.await;
            table
                .update(cx, |t, cx| {
                    t.delegate_mut().built(id, made);
                    cx.notify();
                })
                .ok();
        });
        self.building = Some(Building { id, recipe, again: false, _task: task });
    }

    /// A thread built a list: shown, and built anew if asked for meanwhile.
    fn built(&mut self, id: u64, made: Made) {
        let Some(building) = self.building.take_if(|b| b.id == id) else { return };
        self.take(building.recipe, made);
        if building.again {
            self.rebuild();
        }
    }

    fn take(&mut self, recipe: Recipe, made: Made) {
        for (path, modified) in &made.photos_wanted {
            photos::want(path, *modified);
        }
        self.entries = made.entries;
        // In another order perhaps.
        self.drag = None;
        self.listed += 1;
        self.unfiltered = made.unfiltered;
        self.rows = made.rows;
        if self.selection.iter().any(|n| !made.places.contains_key(n)) {
            self.selection.retain(|n| made.places.contains_key(n));
        }
        if self.cursor.is_some_and(|c| !made.places.contains_key(&c)) {
            self.cursor = None;
        }
        self.places = Some(made.places);
        self.cost = made.cost;
        self.made_from = Some(recipe);
    }
}
