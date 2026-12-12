//! "Details": what is selected (or, with nothing selected, the folder shown):
//! counts, total size, newest and oldest change, the split by file type and
//! the largest files. While searching, only of the matches. Previews are
//! the "Preview" panel's.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_core::{NodeId, NodeKind, TreeView, format};

use crate::icons::{self, IconCache, SharedIcons};
use crate::model::{self, Matches, SharedTree};

dock_panel!(DetailsPanel, "details", tr!("Details"));

pub enum DetailsEvent {
    /// Go to this file in its folder.
    Reveal(NodeId),
    /// Show these files as one table.
    ShowFiles { title: String, nodes: Vec<NodeId> },
    /// [F] or [Space]: the file selected in the preview, over the whole window.
    Fullscreen,
}

impl EventEmitter<DetailsEvent> for DetailsPanel {}

/// Folders are walked to the bottom, but not forever.
const MAX_VISITED: usize = 3_000_000;
/// While a scan grows the tree, recount at most this often.
const RECOUNT_EVERY: Duration = Duration::from_secs(1);
const TYPE_ROWS: usize = 8;
const LARGEST: usize = 6;

#[derive(Default)]
struct Stats {
    files: u64,
    dirs: u64,
    size: u64,
    /// What the files take on the drive.
    allocated: u64,
    newest: i64,
    oldest: i64,
    /// Extension (lower case, "" for none) → (count, bytes).
    by_type: Vec<(String, u64, u64)>,
    largest: Vec<NodeId>,
    truncated: bool,
}

pub struct DetailsPanel {
    tree: Option<SharedTree>,
    icons: Option<SharedIcons>,
    focus: FocusHandle,
    /// The entries described; empty means "the folder".
    nodes: Vec<NodeId>,
    folder: NodeId,
    stats: Stats,
    /// What `stats` are of: the entries, the folder, the tree's version.
    key: Option<(Vec<NodeId>, NodeId, u64)>,
    counted_at: Option<Instant>,
    /// While searching: only these count.
    matches: Option<Matches>,
    /// To be counted anew – once the panel is drawn (closed, it never is).
    wanted: bool,
    /// A count running on a thread.
    counting: Option<Counting>,
    /// How many counts were started (tests).
    #[cfg(test)]
    counts: usize,
}

/// A count running on a thread: of what, from which tree.
struct Counting {
    nodes: Vec<NodeId>,
    folder: NodeId,
    matches: Option<usize>,
    version: u64,
    /// Asked for again meanwhile, from a newer tree: counted anew after.
    again: bool,
    _task: Task<()>,
}

impl DetailsPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            tree: None,
            icons: None,
            focus: cx.focus_handle(),
            nodes: Vec::new(),
            folder: 0,
            stats: Stats::default(),
            key: None,
            counted_at: None,
            matches: None,
            wanted: false,
            counting: None,
            #[cfg(test)]
            counts: 0,
        }
    }

    pub fn set_tree(&mut self, tree: SharedTree, icons: SharedIcons, cx: &mut Context<Self>) {
        self.tree = Some(tree);
        self.icons = Some(icons);
        self.key = None;
        self.counting = None;
        cx.notify();
    }

    /// What it describes (tests).
    #[cfg(test)]
    pub fn nodes(&self) -> &[NodeId] {
        &self.nodes
    }

    /// Describe `nodes`, or `folder` if nothing is selected. Cheap to call
    /// often: it only recounts when the selection or the tree changed –
    /// and only once the panel is drawn, on a thread.
    pub fn show(&mut self, nodes: Vec<NodeId>, folder: NodeId, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let version = tree.borrow().version();
        let same_subject = self.key.as_ref().is_some_and(|(n, f, _)| *n == nodes && *f == folder);
        if same_subject {
            let fresh = self.key.as_ref().is_some_and(|(_, _, v)| *v == version);
            let recently = self.counted_at.is_some_and(|t| t.elapsed() < RECOUNT_EVERY);
            if fresh || recently {
                return;
            }
        }
        // Being counted already, from this tree.
        if self.counting.as_ref().is_some_and(|c| c.nodes == nodes && c.folder == folder && c.version == version) {
            return;
        }
        self.nodes = nodes;
        self.folder = folder;
        self.want_count(cx);
    }

    /// While searching: count only the matches (`None`: everything).
    pub fn set_matches(&mut self, matches: Option<Matches>, cx: &mut Context<Self>) {
        self.matches = matches;
        if self.tree.is_some() && self.key.is_some() {
            self.want_count(cx);
        }
    }

    fn want_count(&mut self, cx: &mut Context<Self>) {
        self.wanted = true;
        cx.notify();
    }

    /// Counts on a thread what is described now; a count of something
    /// else that still runs is dropped, one of the same waited for.
    fn count_now(&mut self, cx: &mut Context<Self>) {
        let matches_key = self.matches.as_ref().map(Matches::key);
        if let Some(counting) = &mut self.counting
            && counting.nodes == self.nodes
            && counting.folder == self.folder
            && counting.matches == matches_key
        {
            // The same from a newer tree: after this one (dropped for each
            // newer one, none would be done while a scan runs).
            counting.again = true;
            return;
        }
        let Some(tree) = self.tree.clone() else { return };
        let (handle, version) = (tree.handle(), tree.borrow().version());
        #[cfg(test)]
        {
            self.counts += 1;
        }
        let (nodes, folder, subject) = (self.nodes.clone(), self.folder, self.subject());
        let matches = self.matches.clone();
        let work = cx.background_executor().spawn(async move {
            let tree = handle.view();
            (count(&tree, &subject, matches.as_ref()), tree.version())
        });
        let task = cx.spawn(async move |this, cx| {
            let (stats, version) = work.await;
            this.update(cx, |this, cx| this.counted(stats, version, cx)).ok();
        });
        self.counting = Some(Counting { nodes, folder, matches: matches_key, version, again: false, _task: task });
    }

    fn counted(&mut self, stats: Stats, version: u64, cx: &mut Context<Self>) {
        let Some(counting) = self.counting.take() else { return };
        self.stats = stats;
        self.counted_at = Some(Instant::now());
        self.key = Some((counting.nodes, counting.folder, version));
        // Something else was asked for meanwhile: that next.
        if counting.again || counting.matches != self.matches.as_ref().map(Matches::key) || self.key.as_ref().is_some_and(|(n, f, _)| *n != self.nodes || *f != self.folder) {
            self.wanted = true;
        }
        cx.notify();
    }

    /// Whether the figures shown are of something else (it is being counted).
    fn outdated(&self) -> bool {
        !self.key.as_ref().is_some_and(|(n, f, _)| *n == self.nodes && *f == self.folder)
            || self.counting.as_ref().is_some_and(|c| c.matches != self.matches.as_ref().map(Matches::key))
    }

    /// What the statistics are about: the selection, or the folder.
    fn subject(&self) -> Vec<NodeId> {
        if self.nodes.is_empty() { vec![self.folder] } else { self.nodes.clone() }
    }

    /// The files of one type (`"…"`: of the types not listed) as a table.
    fn show_type(&mut self, ext: String, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let listed: Vec<String> = self.stats.by_type.iter().map(|(e, _, _)| e.clone()).filter(|e| e != "…").collect();
        let what = match ext.as_str() {
            "" => tr!("Files without an extension").to_string(),
            "…" => tr!("Files of other types").to_string(),
            _ => tr!(".{ext} files", ext = ext),
        };
        let title = tr!("{what} in {place}", what = what, place = self.subject_name(&tree.borrow()));
        let keep = move |name: &str| {
            let file_ext = model::extension(name).unwrap_or_default();
            if ext == "…" { !listed.contains(&file_ext) } else { file_ext == ext }
        };
        self.show_files_where(title, keep, cx);
    }

    fn show_all_files(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let title = tr!("{what} in {place}", what = tr!("All files"), place = self.subject_name(&tree.borrow()));
        self.show_files_where(title, |_| true, cx);
    }

    /// The files described whose name passes `keep` as a table – found on
    /// a thread.
    fn show_files_where(&mut self, title: String, keep: impl Fn(&str) -> bool + Send + 'static, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let (handle, subject, matches) = (tree.handle(), self.subject(), self.matches.clone());
        let work = cx.background_executor().spawn(async move { files_below(&handle.view(), &subject, matches.as_ref(), keep) });
        cx.spawn(async move |this, cx| {
            let nodes = work.await;
            this.update(cx, |_, cx| cx.emit(DetailsEvent::ShowFiles { title, nodes })).ok();
        })
        .detach();
    }

    /// What the statistics are about, to follow "in": the quoted name, or
    /// the number of selected items.
    fn subject_name(&self, tree: &TreeView) -> String {
        match self.nodes.as_slice() {
            [] => tr!("\"{name}\"", name = model::display_name(tree, self.folder)),
            [node] => tr!("\"{name}\"", name = model::display_name(tree, *node)),
            nodes => trn!(nodes.len(), "{n} selected item", "{n} selected items"),
        }
    }

    fn render_body(&self, tree: &TreeView, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let s = &self.stats;
        let muted = theme.muted_foreground;
        let single = match self.nodes.as_slice() {
            [node] => Some(*node),
            [] => Some(self.folder),
            _ => None,
        };

        let heading = match single {
            Some(node) => {
                let image = self.icons.as_ref().and_then(|i| IconCache::for_node(i, tree, node, false, cx));
                h_flex()
                    .gap_2()
                    .child(icons::icon_element(image, model::icon_for(tree, node, false), theme.primary))
                    .child(
                        v_flex()
                            .min_w(px(0.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_ellipsis().overflow_hidden().whitespace_nowrap().child(model::display_name(tree, node).to_string()))
                            .child(div().text_xs().text_color(muted).text_ellipsis().overflow_hidden().whitespace_nowrap().child(tree.path(node).display().to_string())),
                    )
                    .into_any_element()
            }
            None => div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(trn!(self.nodes.len(), "{n} item selected", "{n} items selected"))
                .into_any_element(),
        };

        // While searching the numbers are of the matches only: say so.
        let restricted = self.matches.is_some().then(|| {
            div().id("details-restricted").text_xs().text_color(theme.primary).child(tr!("Only what the search found"))
        });
        let fact = |label: &'static str, value: String| {
            h_flex()
                .justify_between()
                .gap_2()
                .text_sm()
                .child(div().text_color(muted).child(label))
                .child(div().text_right().child(value))
        };
        let single_file = single.is_some_and(|n| tree.node(n).kind == NodeKind::File);
        let mut facts = v_flex()
            .gap_1()
            .child(fact(tr!("Size"), format::bytes(s.size)))
            .child(fact(tr!("Size on disk"), format::bytes(s.allocated)));
        if single_file {
            let node = single.unwrap_or_default();
            facts = facts
                .child(fact(tr!("Type"), model::type_name(tree, node)))
                .child(fact(tr!("Modified"), model::format_date(tree.node(node).modified)));
        } else {
            facts = facts
                .child(fact(tr!("Files"), format::count(s.files)))
                .child(fact(tr!("Folders"), format::count(s.dirs)))
                .child(fact(tr!("Newest change"), model::format_date(s.newest)))
                .child(fact(tr!("Oldest change"), model::format_date(s.oldest)));
        }

        let types = (!single_file && !s.by_type.is_empty()).then(|| {
            let total = s.size.max(1);
            v_flex()
                .gap_1()
                .child(div().text_xs().text_color(muted).child(tr!("By file type – click for a table")))
                .children(s.by_type.iter().enumerate().map(|(ix, (ext, count, bytes))| {
                    let share = *bytes as f32 / total as f32;
                    let label = match ext.as_str() {
                        "" => tr!("no extension").to_string(),
                        "…" => tr!("other types").to_string(),
                        _ => format!(".{ext}"),
                    };
                    let ext = ext.clone();
                    v_flex()
                        .id(("type", ix))
                        .gap_0p5()
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover))
                        .on_click(cx.listener(move |this, _, _, cx| this.show_type(ext.clone(), cx)))
                        .child(
                            h_flex()
                                .justify_between()
                                .text_xs()
                                .child(div().child(label))
                                .child(div().text_color(muted).child(format!("{} · {}", format::count(*count), format::bytes(*bytes)))),
                        )
                        .child(
                            div()
                                .h(px(6.))
                                .w_full()
                                .rounded_sm()
                                .bg(theme.muted)
                                .child(div().h_full().rounded_sm().bg(theme.primary).w(relative(share))),
                        )
                }))
        });

        let largest = (!single_file && s.largest.len() > 1).then(|| {
            v_flex()
                .gap_1()
                .child(div().text_xs().text_color(muted).child(tr!("Largest files – click to go there")))
                .children(s.largest.iter().enumerate().map(|(ix, &n)| {
                    let path = tree.path(n).display().to_string();
                    h_flex()
                        .id(("largest", ix))
                        .justify_between()
                        .gap_2()
                        .px_1()
                        .rounded_sm()
                        .text_xs()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover))
                        .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(DetailsEvent::Reveal(n))))
                        .child(div().min_w(px(0.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(tree.name(n).to_string()))
                        .child(div().flex_shrink_0().text_color(muted).child(format::bytes(tree.node(n).size)))
                }))
                .child(
                    div()
                        .id("all-files")
                        .px_1()
                        .text_xs()
                        .text_color(theme.primary)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .on_click(cx.listener(|this, _, _, cx| this.show_all_files(cx)))
                        .child(trn!(s.files, "{n} file as a table", "All {n} files as a table")),
                )
        });

        v_flex()
            .gap_4()
            .p_3()
            .child(heading)
            .children(restricted)
            // Still of something else, while that is counted: dimmed.
            .child(v_flex().gap_4().when(self.outdated(), |this| this.opacity(0.5)).child(facts).children(types).children(largest))
            .when(s.truncated, |this| {
                this.child(div().text_xs().text_color(muted).child(tr!("Very many entries – statistics truncated.")))
            })
            .into_any_element()
    }
}

/// The entries at and below `roots` that count, each with whether it counts
/// whole: everything without a search; while searching the matches (inside
/// a matching folder everything) and the folders holding matches – the
/// rest is not even walked.
fn walk(tree: &TreeView, roots: &[NodeId], matches: Option<&Matches>, mut visit: impl FnMut(NodeId) -> bool) {
    let mut stack: Vec<(NodeId, bool)> = roots.iter().map(|&r| (r, matches.is_none_or(|m| m.whole(tree, r)))).collect();
    while let Some((id, whole)) = stack.pop() {
        let node = tree.node(id);
        let counts = whole || (node.is_dir() && matches.is_some_and(|m| m.holds(id)));
        if !counts || !visit(id) {
            continue;
        }
        if node.is_dir() {
            stack.extend(tree.live_children(id).map(|c| (c, whole || matches.is_some_and(|m| m.hits.contains(&c)))));
        }
    }
}

/// Totals over the given entries and everything below them (while
/// searching, over the matches among them).
fn count(tree: &TreeView, roots: &[NodeId], matches: Option<&Matches>) -> Stats {
    let mut stats = Stats { oldest: i64::MAX, ..Default::default() };
    let mut by_type: HashMap<String, (u64, u64)> = HashMap::new();
    let mut largest: Vec<NodeId> = Vec::new();
    let mut visited = 0usize;
    let mut take = |stats: &mut Stats, id: NodeId| {
        let node = tree.node(id);
        match node.kind {
            NodeKind::Dir => stats.dirs += 1,
            NodeKind::File => {
                stats.files += 1;
                stats.size += node.size;
                stats.allocated += node.allocated;
                if node.modified > 0 {
                    stats.newest = stats.newest.max(node.modified);
                    stats.oldest = stats.oldest.min(node.modified);
                }
                let entry = by_type.entry(model::extension(tree.name(id)).unwrap_or_default()).or_default();
                entry.0 += 1;
                entry.1 += node.size;
                if largest.len() < LARGEST || node.size > tree.node(*largest.last().unwrap_or(&id)).size {
                    let at = largest.partition_point(|&l| tree.node(l).size >= node.size);
                    largest.insert(at, id);
                    largest.truncate(LARGEST);
                }
            }
            NodeKind::Link => {}
        }
    };
    walk(tree, roots, matches, |id| {
        visited += 1;
        if visited > MAX_VISITED {
            stats.truncated = true;
            return false;
        }
        // The roots themselves count as entries unless a root is the folder shown.
        if !(roots.len() == 1 && roots[0] == id && tree.node(id).is_dir()) {
            take(&mut stats, id);
        }
        true
    });
    if stats.oldest == i64::MAX {
        stats.oldest = 0;
    }
    let mut types: Vec<(String, u64, u64)> = by_type.into_iter().map(|(e, (c, b))| (e, c, b)).collect();
    types.sort_by_key(|(_, _, bytes)| std::cmp::Reverse(*bytes));
    if types.len() > TYPE_ROWS {
        let rest = types.split_off(TYPE_ROWS - 1);
        let (count, bytes) = rest.iter().fold((0, 0), |(c, b), (_, rc, rb)| (c + rc, b + rb));
        types.push(("…".to_string(), count, bytes));
    }
    stats.by_type = types;
    stats.largest = largest;
    stats
}

/// The files at or below `roots` whose name passes `keep` (while
/// searching, among the matches).
fn files_below(tree: &TreeView, roots: &[NodeId], matches: Option<&Matches>, keep: impl Fn(&str) -> bool) -> Vec<NodeId> {
    let mut files = Vec::new();
    let mut visited = 0usize;
    walk(tree, roots, matches, |id| {
        visited += 1;
        if tree.node(id).kind == NodeKind::File && keep(tree.name(id)) {
            files.push(id);
        }
        visited <= MAX_VISITED
    });
    files
}

impl Focusable for DetailsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DetailsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drawn: the panel is open, and what it describes is counted now.
        if std::mem::take(&mut self.wanted) {
            self.count_now(cx);
        }
        let body = match self.tree.clone() {
            Some(tree) => self.render_body(&tree.borrow(), cx),
            None => div().into_any_element(),
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            // [F] or [Space]: the file selected over the whole window.
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                let keystroke = &event.keystroke;
                if matches!(keystroke.key.as_str(), "f" | "space") && !keystroke.modifiers.modified() {
                    cx.emit(DetailsEvent::Fullscreen);
                    cx.stop_propagation();
                }
            }))
            .child(div().id("details-scroll").flex_1().min_h(px(0.)).overflow_y_scroll().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::{count, files_below};
    use crate::model::Matches;
    use std::sync::Arc;
    use platzwart_core::search::{self, Exclusions, Query, SearchOptions};

    /// While searching, the figures and the split by type are of the
    /// matches only, and a type's table lists only matching files.
    #[test]
    fn counts_follow_the_search() {
        let root = std::env::temp_dir().join(format!("platzwart-details-matches-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("app/src")).unwrap();
        std::fs::create_dir_all(root.join("fotos")).unwrap();
        for (file, size) in [("app/main.rs", 30), ("app/src/lib.rs", 100), ("app/build.cpp", 50), ("app/handbuch.pdf", 5000), ("fotos/bild.jpg", 9000)] {
            std::fs::write(root.join(file), vec![b'x'; size]).unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let top = tree.node(tree.root()).first_child;
        let app = tree.find_path(&root.join("app")).unwrap();

        let all = count(&tree.view(platzwart_core::ALL), &[top], None);
        assert_eq!((all.files, all.size), (5, 14180));

        let options = SearchOptions { extensions: search::type_group("code").unwrap().iter().map(|e| e.to_string()).collect(), ..Default::default() };
        let query = Query::new(&options).unwrap().unwrap();
        let hits = search::find_by_name(&tree.view(platzwart_core::ALL), top, &query, &Exclusions::default(), usize::MAX);
        let matches = Matches { hits: Arc::new(hits.iter().copied().collect()), matched: Arc::new(search::matched_below(&tree.view(platzwart_core::ALL), &hits)) };
        let found = count(&tree.view(platzwart_core::ALL), &[top], Some(&matches));
        assert_eq!((found.files, found.size), (3, 180));
        let on_disk = |path: &str| tree.node(tree.find_path(&root.join(path)).unwrap()).allocated;
        assert_eq!(found.allocated, on_disk("app/main.rs") + on_disk("app/src/lib.rs") + on_disk("app/build.cpp"));
        assert_eq!(all.allocated, tree.node(top).allocated);
        let mut types: Vec<(String, u64, u64)> = found.by_type.clone();
        types.sort();
        assert_eq!(types, [("cpp".to_string(), 1, 50), ("rs".to_string(), 2, 130)]);
        assert_eq!(found.dirs, 2, "app and src hold matches, fotos not");
        assert_eq!(found.largest.len(), 3);
        // Selected "app": the same three.
        assert_eq!(count(&tree.view(platzwart_core::ALL), &[app], Some(&matches)).files, 3);
        // A type's table: only matching files.
        assert_eq!(files_below(&tree.view(platzwart_core::ALL), &[top], Some(&matches), |n| n.ends_with(".rs")).len(), 2);
        assert_eq!(files_below(&tree.view(platzwart_core::ALL), &[top], Some(&matches), |_| true).len(), 3);
        assert_eq!(files_below(&tree.view(platzwart_core::ALL), &[top], None, |_| true).len(), 5);
    }
}

#[cfg(test)]
mod key_tests {
    use super::{DetailsEvent, DetailsPanel};
    use gpui_kit::{Focusable as _, TestAppContext};
    use std::cell::Cell;
    use std::rc::Rc;

    /// [F] and [Space] in the details ask for the file in full screen, with
    /// Ctrl not (drawn in a window never shown).
    #[gpui_kit::test]
    fn f_asks_for_the_full_screen(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (details, cx) = cx.add_window_view(|_, cx| DetailsPanel::new(cx));
        let asked = Rc::new(Cell::new(0));
        let count = asked.clone();
        cx.update(|_, cx| {
            cx.subscribe(&details, move |_, event: &DetailsEvent, _| {
                if matches!(event, DetailsEvent::Fullscreen) {
                    count.set(count.get() + 1);
                }
            })
            .detach();
        });
        cx.update(|window, cx| window.focus(&details.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("f");
        assert_eq!(asked.get(), 1);
        cx.simulate_keystrokes("space");
        assert_eq!(asked.get(), 2);
        cx.simulate_keystrokes("ctrl-f g");
        assert_eq!(asked.get(), 2, "other keys not");
    }
}

#[cfg(test)]
mod thread_tests {
    use super::DetailsPanel;
    use crate::model::SharedTree;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
    use platzwart_core::NodeId;

    /// A folder with three files below it, scanned.
    fn tree(name: &str) -> (SharedTree, NodeId) {
        let root = std::env::temp_dir().join(format!("platzwart-details-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for file in ["a.txt", "b.txt", "sub/c.txt"] {
            std::fs::write(root.join(file), file).unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let top = tree.find_path(&root).unwrap();
        (SharedTree::new(tree, platzwart_core::ALL), top)
    }

    /// Describes `top` (no icons: nothing asked of the system).
    fn describe(details: &Entity<DetailsPanel>, cx: &mut VisualTestContext, tree: &SharedTree, top: NodeId) {
        details.update(cx, |d, cx| {
            d.tree = Some(tree.clone());
            d.show(Vec::new(), top, cx);
        });
    }

    fn drawn(cx: &mut VisualTestContext) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    /// Counted on a thread, and only once the panel is drawn – closed, it
    /// counts nothing.
    #[gpui_kit::test]
    fn counts_on_a_thread_once_drawn(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (tree, top) = tree("drawn");
        // Closed: in no window, never drawn.
        let closed = cx.new(DetailsPanel::new);
        {
            let empty = cx.add_empty_window();
            describe(&closed, empty, &tree, top);
            drawn(empty);
            assert_eq!(closed.read_with(empty, |d, _| (d.counts, d.key.is_some())), (0, false), "a closed panel counts nothing");
        }
        // Open: counted as it is drawn – on a thread, so not at once.
        let (open, cx) = cx.add_window_view(|_, cx| DetailsPanel::new(cx));
        describe(&open, cx, &tree, top);
        assert_eq!(open.read_with(cx, |d, _| (d.counts, d.key.is_some())), (1, false), "counting, not counted at once");
        cx.run_until_parked();
        assert_eq!(open.read_with(cx, |d, _| (d.counts, d.stats.files, d.stats.dirs)), (1, 3, 1));
        // Asked for again: counted when drawn.
        open.update(cx, |d, cx| d.want_count(cx));
        drawn(cx);
        assert_eq!(open.read_with(cx, |d, _| d.counts), 2, "counted when drawn");
    }

    /// Asked for the same again while it is counted (the tree changed), the
    /// count is not dropped – while a scan runs none would ever be done –,
    /// but counted anew after.
    #[gpui_kit::test]
    fn the_same_count_is_waited_for(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (tree, top) = tree("again");
        let (open, cx) = cx.add_window_view(|_, cx| DetailsPanel::new(cx));
        // Drawn: being counted. Then the same again.
        describe(&open, cx, &tree, top);
        open.update(cx, |d, cx| d.count_now(cx));
        assert_eq!(open.read_with(cx, |d, _| d.counts), 1, "the second waits");
        drawn(cx);
        drawn(cx);
        assert_eq!(open.read_with(cx, |d, _| (d.counts, d.stats.files)), (2, 3), "then counted anew");
    }
}
