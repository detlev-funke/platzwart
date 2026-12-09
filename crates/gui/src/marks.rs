//! Marks: files put on lists with a key – [^], [1] … [9] – each list a
//! file of its own in the folder of the files it holds, named after the
//! key (`1.filelist`, `^.filelist`), a file name a line (UTF-8). The key
//! again takes the file off; a list left empty is deleted. Any other
//! `.filelist` (written by hand: `favoriten.filelist`) counts just the
//! same. Search and exclusions take `&1` – the list's name – for what such
//! lists hold below the folder searched.
//!
//! A folder's lists are read once, when first asked about, and kept in
//! step with the marks made here (edited elsewhere, they are read again
//! after `forget`). What is known of them is shared by the window and the
//! threads that read and write them (files, perhaps far away) and find
//! their members (all of the tree): drawn, a file shows the lists known –
//! its folder's are read on a thread, and the windows drawn again then.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use platzwart_core::{NodeId, TreeView};

/// The ending of list files.
pub const ENDING: &str = "filelist";

/// The list a key marks for: [^] (on a US keyboard [`]) and [1] … [9].
pub fn list_of_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "^" | "`" => "^",
        "1" => "1",
        "2" => "2",
        "3" => "3",
        "4" => "4",
        "5" => "5",
        "6" => "6",
        "7" => "7",
        "8" => "8",
        "9" => "9",
        _ => return None,
    })
}

/// A folder's lists: by name, the file names on it.
type Lists = BTreeMap<String, BTreeSet<String>>;

/// What is known of the lists.
#[derive(Default)]
struct State {
    /// By folder, those read (and written here since).
    folders: HashMap<PathBuf, Lists>,
    /// The names of the lists seen so far (read, written, in the scanned tree).
    known: BTreeSet<String>,
    /// Folders a thread reads the lists of, for files drawn.
    reading: HashSet<PathBuf>,
}

impl State {
    /// Takes in `lists`, read from `folder` – unless lists of it came
    /// meanwhile (written here: newer).
    fn take_in(&mut self, folder: &Path, lists: Lists) {
        for name in lists.keys() {
            learn_in(&mut self.known, name);
        }
        self.folders.entry(folder.to_path_buf()).or_insert(lists);
    }
}

#[cfg(not(test))]
static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(Mutex::default);

// In tests each its own: their threads – gpui's – are the test's thread.
#[cfg(test)]
thread_local! {
    static STATE: Mutex<State> = Mutex::default();
}

/// What is known of the lists, for a moment (never while reading or
/// writing files).
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    #[cfg(not(test))]
    return f(&mut STATE.lock().unwrap_or_else(PoisonError::into_inner));
    #[cfg(test)]
    return STATE.with(|state| f(&mut state.lock().unwrap_or_else(PoisonError::into_inner)));
}

/// One toggle at a time: each reads the lists, then writes them.
static WRITING: Mutex<()> = Mutex::new(());

fn learn_in(known: &mut BTreeSet<String>, name: &str) {
    if !known.contains(name) {
        known.insert(name.to_string());
    }
}

fn learn(name: &str) {
    with_state(|state| learn_in(&mut state.known, name));
}

/// The lists there are (as far as seen): the keys' first ([^], [1] …), the
/// others by name.
pub fn known_lists() -> Vec<String> {
    let mut lists: Vec<String> = with_state(|state| state.known.iter().cloned().collect());
    lists.sort_by_key(|name| (list_of_key(name).is_none(), name.to_lowercase()));
    lists
}

/// Takes note of the lists in the scanned tree (their `.filelist` files).
pub fn learn_from_tree(tree: &TreeView) {
    let mut stack = vec![tree.root()];
    while let Some(id) = stack.pop() {
        for child in tree.live_children(id) {
            if tree.node(child).is_dir() {
                stack.push(child);
            } else if let Some((stem, ending)) = tree.name(child).rsplit_once('.')
                && ending.eq_ignore_ascii_case(ENDING)
                && !stem.is_empty()
            {
                learn(stem);
            }
        }
    }
}

/// The lists of `folder`, read from its `.filelist` files.
fn read_lists(folder: &Path) -> Lists {
    let mut lists = Lists::new();
    let Ok(entries) = std::fs::read_dir(folder) else { return lists };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case(ENDING)) {
            continue;
        }
        let Some(name) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let names: BTreeSet<String> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
        if !names.is_empty() {
            lists.insert(name, names);
        }
    }
    lists
}

/// `f` on the lists of `folder` – read first if not known yet (outside of
/// the state, which others may want meanwhile).
fn with_folder<R>(folder: &Path, f: impl FnOnce(&mut Lists) -> R) -> R {
    let mut f = Some(f);
    loop {
        let done = with_state(|state| state.folders.get_mut(folder).map(|lists| f.take().expect("called once")(lists)));
        if let Some(result) = done {
            return result;
        }
        let lists = read_lists(folder);
        with_state(|state| state.take_in(folder, lists));
    }
}

/// The names of the lists among `lists` that hold `name`.
fn holding(lists: &Lists, name: &str) -> Vec<String> {
    lists.iter().filter(|(_, names)| names.contains(name)).map(|(list, _)| list.clone()).collect()
}

/// The lists the file at `path` is on, by name – read from its folder if
/// not known yet (on the window's thread only what a user's act needs).
pub fn lists_of(path: &Path) -> Vec<String> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else { return Vec::new() };
    let name = name.to_string_lossy();
    with_folder(folder, |lists| holding(lists, &name))
}

/// The lists the file at `path` is on as far as known now – none if its
/// folder's are not read yet.
pub fn lists_known(path: &Path) -> Vec<String> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else { return Vec::new() };
    let name = name.to_string_lossy();
    with_state(|state| state.folders.get(folder).map(|lists| holding(lists, &name))).unwrap_or_default()
}

/// The lists the file at `path` is on, for drawing it: as far as known.
/// Its folder's lists not known yet are read on a thread, and the windows
/// drawn again once they are.
pub fn lists_shown(path: &Path, cx: &gpui_kit::App) -> Vec<String> {
    let Some(folder) = path.parent() else { return Vec::new() };
    let read = with_state(|state| !state.folders.contains_key(folder) && state.reading.insert(folder.to_path_buf()));
    if read {
        let folder = folder.to_path_buf();
        let reading = cx.background_executor().spawn({
            let folder = folder.clone();
            async move { read_lists(&folder) }
        });
        cx.spawn(async move |cx| {
            let lists = reading.await;
            with_state(|state| {
                state.reading.remove(&folder);
                state.take_in(&folder, lists);
            });
            cx.update(|cx| cx.refresh_windows());
        })
        .detach();
    }
    lists_known(path)
}

/// [`toggle`] on a thread – the lists are files, perhaps far away –; `done`
/// gets what came of it, on the window's thread.
pub fn toggle_soon(paths: Vec<PathBuf>, list: &'static str, cx: &gpui_kit::App, done: impl FnOnce(std::io::Result<bool>, &mut gpui_kit::App) + 'static) {
    let toggling = cx.background_executor().spawn(async move { toggle(&paths, list) });
    cx.spawn(async move |cx| {
        let result = toggling.await;
        cx.update(|cx| done(result, cx));
    })
    .detach();
}

/// Puts the files on list `list`, or – if all of them are on it – takes
/// them off; each folder's list file is written (or, left empty, deleted).
/// Whether they are on it now.
pub fn toggle(paths: &[PathBuf], list: &str) -> std::io::Result<bool> {
    let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let on = !paths.iter().all(|p| lists_of(p).iter().any(|l| l == list));
    let mut by_folder: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for path in paths {
        if let (Some(folder), Some(name)) = (path.parent(), path.file_name()) {
            by_folder.entry(folder.to_path_buf()).or_default().push(name.to_string_lossy().into_owned());
        }
    }
    if on {
        learn(list);
    }
    for (folder, names) in by_folder {
        let file = folder.join(format!("{list}.{ENDING}"));
        let text = with_folder(&folder, |lists| {
            let set = lists.entry(list.to_string()).or_default();
            for name in names {
                if on {
                    set.insert(name);
                } else {
                    set.remove(&name);
                }
            }
            let text: String = set.iter().map(|name| format!("{name}\n")).collect();
            if set.is_empty() {
                lists.remove(list);
            }
            text
        });
        if text.is_empty() {
            match std::fs::remove_file(&file) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
        } else {
            std::fs::write(&file, text)?;
        }
    }
    Ok(on)
}

/// The list a file is, by its name (`1` for `1.filelist`); `None`: no list.
pub fn list_name(file_name: &str) -> Option<&str> {
    file_name.rsplit_once('.').filter(|(stem, ending)| !stem.is_empty() && ending.eq_ignore_ascii_case(ENDING)).map(|(stem, _)| stem)
}

/// The files the list file `list_file` holds, in its folder (also those
/// left out, as they are, by such a list).
pub fn files_of(tree: &TreeView, list_file: NodeId) -> Vec<NodeId> {
    let Some(list) = list_name(tree.name(list_file)).map(str::to_string) else { return Vec::new() };
    let folder = tree.node(list_file).parent;
    let names: HashSet<String> = with_folder(&tree.path(folder), |lists| lists.get(&list).cloned().unwrap_or_default().into_iter().collect());
    tree.node(folder).children().filter(|&c| !tree.node(c).removed && names.contains(tree.name(c))).collect()
}

/// Lists are read again from disk the next time they are asked about.
pub fn forget() {
    with_state(|state| state.folders.clear());
}

/// The files that lists named `lists` hold, at or below `scope`: from
/// their `.filelist` files in the tree, and those written here meanwhile.
pub fn members(tree: &TreeView, scope: NodeId, lists: &[String]) -> HashSet<NodeId> {
    let mut members = HashSet::new();
    if lists.is_empty() {
        return members;
    }
    let wanted = |name: &str| {
        name.rsplit_once('.').is_some_and(|(stem, ending)| ending.eq_ignore_ascii_case(ENDING) && lists.iter().any(|l| l.eq_ignore_ascii_case(stem)))
    };
    // The folders below `scope` with a list asked for: in the tree, and
    // those written to here (perhaps not scanned yet).
    let mut folders: BTreeSet<PathBuf> = BTreeSet::new();
    let mut stack = vec![scope];
    while let Some(id) = stack.pop() {
        for child in tree.live_children(id) {
            if tree.node(child).is_dir() {
                stack.push(child);
            } else if wanted(tree.name(child)) {
                folders.insert(tree.path(id));
            }
        }
    }
    let root = tree.path(scope);
    with_state(|state| {
        for (folder, folder_lists) in &state.folders {
            if (scope == tree.root() || folder.starts_with(&root)) && folder_lists.keys().any(|name| lists.iter().any(|l| l.eq_ignore_ascii_case(name))) {
                folders.insert(folder.clone());
            }
        }
    });
    for folder in folders {
        let Some(folder_node) = tree.find_path(&folder) else { continue };
        let names: HashSet<String> = with_folder(&folder, |folder_lists| {
            folder_lists
                .iter()
                .filter(|(name, _)| lists.iter().any(|l| l.eq_ignore_ascii_case(name)))
                .flat_map(|(_, names)| names.iter().cloned())
                .collect()
        });
        // Also those left out already (as they are, by such a list): else
        // they would come back the next time.
        let children = tree.node(folder_node).children();
        members.extend(children.filter(|&c| !tree.node(c).removed && names.contains(tree.name(c))));
    }
    members
}

/// The colour of a list's badge: the keys' lists each their own, others
/// the theme's.
fn color_of(list: &str, fallback: gpui_kit::Hsla) -> gpui_kit::Hsla {
    use gpui_kit::hsla;
    match list {
        "^" => hsla(0., 0., 0.55, 1.),
        "1" => hsla(0.0, 0.7, 0.5, 1.),
        "2" => hsla(0.08, 0.8, 0.5, 1.),
        "3" => hsla(0.14, 0.8, 0.45, 1.),
        "4" => hsla(0.33, 0.6, 0.4, 1.),
        "5" => hsla(0.58, 0.7, 0.5, 1.),
        "6" => hsla(0.75, 0.55, 0.55, 1.),
        "7" => hsla(0.9, 0.6, 0.55, 1.),
        "8" => hsla(0.5, 0.6, 0.4, 1.),
        "9" => hsla(0.05, 0.45, 0.35, 1.),
        _ => fallback,
    }
}

/// The lists a file is on, as small badges (`None`: on none).
pub fn badges(lists: &[String], cx: &gpui_kit::App) -> Option<gpui_kit::AnyElement> {
    use gpui_kit::component::{ActiveTheme as _, h_flex};
    use gpui_kit::{IntoElement as _, ParentElement as _, Styled as _, div, px};
    if lists.is_empty() {
        return None;
    }
    let primary = cx.theme().primary;
    Some(
        h_flex()
            .flex_shrink_0()
            .gap_0p5()
            .children(lists.iter().map(|list| {
                div()
                    .min_w(px(14.))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_center()
                    .text_color(gpui_kit::white())
                    .bg(color_of(list, primary))
                    .child(list.clone())
            }))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::{forget, list_of_key, lists_of, members, toggle};
    use std::path::PathBuf;

    /// The keys mark files on lists of their folder, written as files; the
    /// key again takes them off; an empty list goes. The lists' members
    /// below a folder are found by their name.
    #[test]
    fn marks_on_lists() {
        let dir = std::env::temp_dir().join(format!("platzwart-marks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("urlaub")).unwrap();
        for name in ["a.jpg", "b.jpg", "urlaub/c.jpg"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let (a, b, c) = (dir.join("a.jpg"), dir.join("b.jpg"), dir.join("urlaub/c.jpg"));
        assert_eq!((list_of_key("1"), list_of_key("^"), list_of_key("`"), list_of_key("0")), (Some("1"), Some("^"), Some("^"), None));

        assert!(toggle(std::slice::from_ref(&a), "1").unwrap());
        assert!(toggle(&[b.clone(), c.clone()], "1").unwrap());
        assert!(toggle(std::slice::from_ref(&a), "^").unwrap());
        assert_eq!(std::fs::read_to_string(dir.join("1.filelist")).unwrap(), "a.jpg\nb.jpg\n");
        assert_eq!(std::fs::read_to_string(dir.join("urlaub/1.filelist")).unwrap(), "c.jpg\n");
        assert_eq!(lists_of(&a), ["1", "^"]);
        // Read again from disk: the same.
        forget();
        assert_eq!(lists_of(&a), ["1", "^"]);

        // All marked already: off again; empty: the file goes.
        assert!(!toggle(&[a.clone(), b.clone()], "1").unwrap());
        assert!(lists_of(&b).is_empty());
        assert!(!dir.join("1.filelist").exists() && dir.join("^.filelist").exists());
        // Mixed: all on.
        assert!(toggle(&[a.clone(), b.clone()], "^").unwrap());
        assert_eq!(lists_of(&b), ["^"]);

        // Found below a folder by name (also lists written by hand).
        std::fs::write(dir.join("urlaub/favoriten.filelist"), "c.jpg\n\n").unwrap();
        let tree = platzwart_core::scan(&dir).unwrap();
        let top = tree.node(tree.root()).first_child;
        let names = |set: std::collections::HashSet<platzwart_core::NodeId>| {
            let mut names: Vec<PathBuf> = set.into_iter().map(|n| tree.path(n)).collect();
            names.sort();
            names
        };
        assert_eq!(names(members(&tree.view(platzwart_core::ALL), top, &["1".into()])), [c.clone()].as_slice());
        assert_eq!(names(members(&tree.view(platzwart_core::ALL), top, &["^".into()])), [a.clone(), b.clone()]);
        assert_eq!(names(members(&tree.view(platzwart_core::ALL), top, &["Favoriten".into()])), std::slice::from_ref(&c));
        let urlaub = tree.find_path(&dir.join("urlaub")).unwrap();
        assert!(members(&tree.view(platzwart_core::ALL), urlaub, &["^".into()]).is_empty(), "only below the folder");
        // A list file opened: the files it holds in its folder.
        let list = tree.find_path(&dir.join("^.filelist")).unwrap();
        let mut held: Vec<PathBuf> = super::files_of(&tree.view(platzwart_core::ALL), list).into_iter().map(|n| tree.path(n)).collect();
        held.sort();
        assert_eq!(held, [a.clone(), b.clone()]);
        assert_eq!((super::list_name("1.filelist"), super::list_name("x.txt"), super::list_name(".filelist")), (Some("1"), None, None));
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod thread_tests {
    use super::{known_lists, lists_known, lists_shown};
    use gpui_kit::{Context, IntoElement, Render, TestAppContext, Window, div};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    /// Draws a file's badges: how many lists it showed, each time.
    struct Drawn {
        path: PathBuf,
        shown: Rc<RefCell<Vec<usize>>>,
    }

    impl Render for Drawn {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.shown.borrow_mut().push(lists_shown(&self.path, cx).len());
            div()
        }
    }

    /// Once all drives are read, the lists in the tree are noted (for the
    /// suggestions) – by a thread, not by the window taking in the last of
    /// the scan.
    #[gpui_kit::test]
    fn the_lists_in_the_tree_read_are_noted_on_a_thread(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The scan runs on threads of its own.
        cx.executor().allow_parking();
        let dir = std::env::temp_dir().join(format!("platzwart-marks-noted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        std::fs::write(dir.join("ferien.filelist"), "a.txt\n").unwrap();
        let index = cx.update(crate::index::Index::shared);
        index.update(cx, |index, cx| index.scan_only(dir.clone(), cx));
        for _ in 0..200 {
            index.update(cx, |index, cx| index.drain_now(cx));
            if !cx.read(|cx| index.read(cx).busy()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!cx.read(|cx| index.read(cx).busy()), "read");
        assert!(known_lists().is_empty(), "not noted by the window");
        cx.run_until_parked();
        assert_eq!(known_lists(), ["ferien"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A file drawn shows the lists known; its folder's are read on a
    /// thread – the window does not wait –, and it is drawn again with
    /// them (in a window never shown).
    #[gpui_kit::test]
    fn the_lists_of_files_drawn_are_read_on_a_thread(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-marks-drawn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bild.jpg"), "x").unwrap();
        std::fs::write(dir.join("urlaub.filelist"), "bild.jpg\n").unwrap();
        let path = dir.join("bild.jpg");
        assert!(cx.update(|cx| lists_shown(&path, cx)).is_empty(), "not read on the window's thread");
        assert!(lists_known(&path).is_empty());
        cx.run_until_parked();
        assert_eq!(lists_known(&path), ["urlaub"]);
        assert_eq!(known_lists(), ["urlaub"]);

        // Drawn in a window: again once read.
        super::forget();
        let shown = Rc::new(RefCell::new(Vec::new()));
        let seen = shown.clone();
        let (_view, cx) = cx.add_window_view(move |_, _| Drawn { path: path.clone(), shown: seen });
        cx.run_until_parked();
        let shown = shown.borrow();
        assert_eq!(shown.first(), Some(&0), "drawn at once, without them");
        assert_eq!(shown.last(), Some(&1), "drawn again with them");
        std::fs::remove_dir_all(&dir).ok();
    }
}
