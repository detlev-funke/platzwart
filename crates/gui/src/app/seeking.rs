//! The search's long work, on a thread: finding the matches by name – anew,
//! or brought up to date from what changed in the tree –, the files a
//! search through contents reads, and what the views need of the matches
//! (the folders on the way to them, what of them lies below each folder).
//! The window goes on as it was meanwhile and shows the result when it
//! comes. One such work at a time: what is asked for while it runs comes
//! after it – unless a new search is asked for, which replaces it.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use platzwart_core::ChangeMark;
use platzwart_core::search::Matched;

use super::*;

/// What the exclusions leave out, as the editor has them: `lists`, the
/// lists among them (`&1`), stand for the files on them – found on a
/// thread, for they take going through the whole tree (see `resolve`).
#[derive(Clone, Default, PartialEq)]
pub(super) struct Leaving {
    pub exclusions: Exclusions,
    pub lists: Vec<String>,
}

impl Leaving {
    /// The exclusions with the files on the lists among them (on a thread).
    pub fn resolve(&self, tree: &TreeView) -> Exclusions {
        let mut exclusions = self.exclusions.clone();
        if !self.lists.is_empty() {
            exclusions.nodes = Arc::new(crate::marks::members(tree, tree.root(), &self.lists).into_iter().collect());
        }
        exclusions
    }
}

impl From<Exclusions> for Leaving {
    fn from(exclusions: Exclusions) -> Self {
        Self { exclusions, lists: Vec::new() }
    }
}

/// The work running for the exclusions (see `Platzwart::count_exclusions`).
pub(super) struct ExclusionsJob {
    /// Asked for again while it ran: once it is done, with the newest.
    pub again: bool,
    /// The exclusions changed in the editor meanwhile: the search too.
    pub refilter: bool,
    pub _paused: crate::index::Paused,
    pub _task: Task<()>,
}

/// A search by name (or for what the lists hold): what it looks for, and
/// when its matches were found – they are found again as the tree changes.
pub(super) struct ByName {
    pub query: Option<Query>,
    /// `&1` in the search: only the files on these lists (found on the
    /// thread, each time: they change on their own).
    pub lists: Vec<String>,
    pub exclusions: Leaving,
    /// The tree as the matches saw it, and when they were found.
    pub found: Option<(ChangeMark, Built)>,
}

/// What a thread works out for the search.
pub(super) enum Seek {
    /// The matches by name below `scope`: anew, or – with `before` – from
    /// those and what changed in the tree since.
    Name {
        scope: NodeId,
        query: Option<Query>,
        lists: Vec<String>,
        exclusions: Leaving,
        before: Option<(Vec<NodeId>, ChangeMark)>,
    },
    /// The files below `scope` a search through contents reads.
    Files { scope: NodeId, query: Query, lists: Vec<String>, exclusions: Leaving },
    /// The matches are known (a search through contents, a list from the
    /// details panel): only what the views need of them.
    Given(Vec<NodeId>),
}

/// What it worked out.
pub(super) struct Sought {
    /// The matches, sorted by node (none for `Seek::Files`).
    pub hits: Vec<NodeId>,
    pub hit_set: HashSet<NodeId>,
    /// Every match and the folders on the way to it.
    pub visible: HashSet<NodeId>,
    pub matched: HashMap<NodeId, Matched>,
    /// For `Seek::Files`: the files to read.
    pub files: Option<Vec<(NodeId, PathBuf)>>,
    /// The tree as it was for this.
    pub mark: ChangeMark,
    pub structure: u64,
    /// How long it took.
    pub cost: Duration,
}

/// Works out `seek` on `tree` (on a thread, see [`Platzwart::seek`]).
pub(super) fn work_out(tree: &TreeView, seek: Seek) -> Sought {
    let started = Instant::now();
    let (mark, structure) = (tree.change_mark(), tree.structure_version());
    let mut files = None;
    let hits = match seek {
        Seek::Name { scope, query, lists, exclusions, before } => {
            let (listed, exclusions) = (members(tree, scope, &lists), exclusions.resolve(tree));
            // Brought up to date where the changes are known (not for the
            // lists, whose members change on their own).
            let updated = match (&query, before) {
                (Some(query), Some((hits, seen))) if listed.is_none() => tree
                    .changes_since(seen)
                    .map(|changes| search::update_by_name(tree, scope, query, &exclusions, &hits, &changes)),
                _ => None,
            };
            updated.unwrap_or_else(|| name_hits(tree, scope, query.as_ref(), listed.as_ref(), &exclusions))
        }
        Seek::Files { scope, query, lists, exclusions } => {
            let (listed, exclusions) = (members(tree, scope, &lists), exclusions.resolve(tree));
            files = Some(
                search::files_below(tree, scope, &exclusions)
                    .into_iter()
                    .filter(|(node, path)| listed.as_ref().is_none_or(|l| l.contains(node)) && query.accepts_path(path))
                    .collect(),
            );
            Vec::new()
        }
        Seek::Given(hits) => hits,
    };
    let visible = search::with_ancestors(tree, &hits);
    let matched = search::matched_below(tree, &hits);
    let hit_set = hits.iter().copied().collect();
    Sought { hits, hit_set, visible, matched, files, mark, structure, cost: started.elapsed() }
}

/// The files on `lists` (`&1`) in `scope`; `None`: no lists asked for.
fn members(tree: &TreeView, scope: NodeId, lists: &[String]) -> Option<HashSet<NodeId>> {
    (!lists.is_empty()).then(|| crate::marks::members(tree, scope, lists))
}

/// The matches by name of `query` in `scope` – without one, what is
/// `listed` –, only what is listed (if anything is), and nothing that
/// `exclusions` leave out. Sorted by node.
fn name_hits(tree: &TreeView, scope: NodeId, query: Option<&Query>, listed: Option<&HashSet<NodeId>>, exclusions: &Exclusions) -> Vec<NodeId> {
    let mut hits = match query {
        Some(query) => {
            let mut hits = search::find_by_name(tree, scope, query, exclusions, usize::MAX);
            if let Some(listed) = listed {
                hits.retain(|h| listed.contains(h));
            }
            hits
        }
        // Only lists: what they hold, but what is left out.
        None => {
            let exclusions = exclusions.matcher();
            listed
                .into_iter()
                .flatten()
                .copied()
                .filter(|&n| {
                    let node = tree.node(n);
                    !tree.ancestors_and_self(n).any(|a| tree.node(a).hidden || tree.node(a).removed)
                        && !exclusions.excludes_node_at(n, tree.name(n), node.is_dir(), node.size, || tree.path(n))
                })
                .collect()
        }
    };
    hits.sort_unstable();
    hits
}

/// The work running for the search.
pub(super) struct SearchJob {
    generation: u64,
    /// Asked for again while it ran: once it is done.
    again: bool,
    _task: Task<()>,
}

impl Platzwart {
    /// What the search needs worked out now, as it stands.
    fn current_seek(&self) -> Option<Seek> {
        let active = self.search.as_ref()?;
        if active.reading.is_some() {
            return None; // The files to read are still being found.
        }
        Some(match &active.by_name {
            Some(by_name) => Seek::Name {
                scope: active.scope,
                query: by_name.query.clone(),
                lists: by_name.lists.clone(),
                exclusions: by_name.exclusions.clone(),
                before: by_name.found.as_ref().map(|(mark, _)| (active.hits.clone(), *mark)),
            },
            None => Seek::Given(active.hits.clone()),
        })
    }

    /// The matches worked out anew for the views; replaces what runs.
    pub(super) fn apply_search_filter(&mut self, cx: &mut Context<Self>) {
        if let Some(seek) = self.current_seek() {
            self.seek(seek, cx);
        }
    }

    /// The same, but after what runs (it would only be replaced again and
    /// again while the tree or the matches keep changing).
    pub(super) fn seek_matches(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &mut self.search_job {
            job.again = true;
            return;
        }
        if let Some(seek) = self.current_seek() {
            self.seek(seek, cx);
        }
    }

    /// Has a thread work out `seek`; what it finds comes to `sought`.
    pub(super) fn seek(&mut self, seek: Seek, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let handle = tree.handle();
        self.search_generation += 1;
        let generation = self.search_generation;
        let work = cx.background_executor().spawn(async move { work_out(&handle.view(), seek) });
        let task = cx.spawn(async move |this, cx| {
            let sought = work.await;
            this.update(cx, |this, cx| this.sought(generation, sought, cx)).ok();
        });
        self.search_job = Some(SearchJob { generation, again: false, _task: task });
    }

    /// No work for the search any more (it ended): what runs is dropped.
    pub(super) fn stop_seeking(&mut self) {
        self.search_job = None;
        self.search_generation += 1;
    }

    /// What a thread worked out: shown, if it is still wanted.
    fn sought(&mut self, generation: u64, sought: Sought, cx: &mut Context<Self>) {
        if self.search_job.as_ref().is_none_or(|job| job.generation != generation) {
            return; // Replaced meanwhile.
        }
        let again = self.search_job.take().is_some_and(|job| job.again);
        let Some(tree) = self.tree.clone() else { return };
        let Some(active) = &mut self.search else { return };
        if let Some(files) = sought.files {
            self.read_contents(files, cx);
            return;
        }
        let mut show = !active.shown;
        match &mut active.by_name {
            Some(by_name) => {
                by_name.found = Some((sought.mark, Built { at: Instant::now(), structure: sought.structure, cost: sought.cost }));
                if sought.hits != active.hits {
                    show = true;
                }
                if show {
                    active.summary = matches_in(sought.hits.len(), tree.borrow().display_name(active.scope));
                    active.hits = sought.hits;
                }
            }
            // The matches given may have grown meanwhile (a search through
            // contents): those that came are worked out next.
            None => show = true,
        }
        if show {
            active.shown = true;
            self.show_matches(sought.hit_set, sought.visible, sought.matched, cx);
        }
        if again {
            self.seek_matches(cx);
        }
        cx.notify();
    }

    /// The views restricted to the matches: the folder tree, the treemap,
    /// the details and the lists – each list built once.
    fn show_matches(&mut self, hits: HashSet<NodeId>, visible: HashSet<NodeId>, matched: HashMap<NodeId, Matched>, cx: &mut Context<Self>) {
        let (visible, matched) = (Arc::new(visible), Arc::new(matched));
        self.folders.update(cx, |f, cx| f.set_filter(Some(visible.clone()), Some(matched.clone()), cx));
        let matches = crate::model::Matches { hits: Arc::new(hits), matched: matched.clone() };
        self.treemap.update(cx, |t, cx| t.set_matches(Some(matches.clone()), cx));
        self.details.update(cx, |d, cx| d.set_matches(Some(matches), cx));
        let active = self.active;
        for (ix, view) in self.views.iter().enumerate() {
            let (visible, matched) = (visible.clone(), matched.clone());
            view.table.update(cx, |t, cx| {
                let list = t.delegate_mut();
                list.set_matched(Some(matched));
                list.set_filter(Some(visible));
                // The active one below, with the matches flat if so.
                if ix != active {
                    list.rebuild();
                }
                cx.notify();
            });
        }
        self.rebuild_list(self.active, cx);
    }

    /// A search through contents: its files found, it reads them now.
    fn read_contents(&mut self, files: Vec<(NodeId, PathBuf)>, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let Some(active) = &mut self.search else { return };
        let Some(query) = active.reading.take() else { return };
        let folder = tree.borrow().display_name(active.scope).to_string();
        active.summary = trn!(files.len(), "Searching {n} file in {folder} …", "Searching {n} files in {folder} …", folder = folder);
        active.contents = Some(search::search_contents(files, &query, content_memory::cache(cx)));
        // No matches yet: the views show none.
        self.apply_search_filter(cx);
    }
}

pub(super) fn matches_in(n: usize, folder: &str) -> String {
    trn!(n, "{n} match in {folder}", "{n} matches in {folder}", folder = folder)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use platzwart_core::search::Exclusions;

    use super::name_hits;

    /// Only what lists hold, without what the exclusions leave out: a
    /// folder given by its whole path too – not another of that name.
    #[test]
    fn listed_without_a_folder_given_by_its_path() {
        let root = std::env::temp_dir().join(format!("platzwart-seeking-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["a/cache", "b/cache"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["a/cache/x.bin", "b/cache/y.bin"] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let view = tree.view(platzwart_core::ALL);
        let (top, x, y) = (tree.find_path(&root).unwrap(), tree.find_path(&root.join("a/cache/x.bin")).unwrap(), tree.find_path(&root.join("b/cache/y.bin")).unwrap());
        let (a_cache, b_cache) = (tree.find_path(&root.join("a/cache")).unwrap(), tree.find_path(&root.join("b/cache")).unwrap());
        let listed: HashSet<_> = [x, y, a_cache, b_cache].into();
        let exclusions = Exclusions { folders: vec![root.join("a").join("cache").to_string_lossy().into_owned()], ..Default::default() };
        // (What lies in it, the window's view hides already.)
        let mut wanted = vec![x, b_cache, y];
        wanted.sort_unstable();
        assert_eq!(name_hits(&view, top, None, Some(&listed), &exclusions), wanted);
    }
}
