//! Long work on the tree runs on threads, and the window never waits for
//! it. The whole app in a window never shown, on a folder of its own under
//! %TEMP%.

use super::app_in_window;
use crate::app::{Origin, Platzwart};
use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn tick(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(crate::app::TICK);
    cx.run_until_parked();
}

/// A fresh folder under %TEMP% with `files`, scanned, the app on it.
fn app_on(cx: &mut TestAppContext, name: &str, files: &[&str]) -> (Entity<Platzwart>, VisualTestContext, PathBuf) {
    cx.update(gpui_kit::init);
    // Scans run on threads of their own.
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-bg-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for file in files {
        std::fs::write(root.join(file), file).unwrap();
    }
    let tree = platzwart_core::scan(&root).unwrap();
    let top = tree.find_path(&root).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    app.update_in(&mut cx, |app, window, cx| app.open_folder(top, Origin::Other, window, cx));
    tick(&mut cx);
    (app, cx, root)
}

fn known(app: &Entity<Platzwart>, cx: &mut VisualTestContext, path: &Path) -> bool {
    app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(path).is_some())
}

/// The node of `path` once the tree has it.
fn node_of(app: &Entity<Platzwart>, cx: &mut VisualTestContext, path: &Path) -> platzwart_core::NodeId {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(node) = app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(path)) {
            return node;
        }
        assert!(Instant::now() < deadline, "{} comes into the tree", path.display());
        tick(cx);
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// "New", renaming in place and Escape on what was just made go to the
/// disk on threads: the window does not wait for it (perhaps on the
/// network).
#[gpui_kit::test]
fn new_entries_and_renames_go_to_the_disk_on_a_thread(cx: &mut TestAppContext) {
    use crate::model::NewKind;
    let (app, mut cx, root) = app_on(cx, "new-entry", &["a.txt"]);
    let cx = &mut cx;
    let folder = root.join(NewKind::Folder.default_name());
    app.update(cx, |app, cx| app.create_entry(NewKind::Folder, &root, None, true, cx));
    assert!(!folder.exists(), "not yet: made on a thread");
    cx.run_until_parked();
    assert!(folder.is_dir(), "then made");

    let node = node_of(&app, cx, &folder);
    app.update_in(cx, |app, window, cx| app.finish_rename(node, "Fotos", window, cx));
    assert!(folder.exists() && !root.join("Fotos").exists(), "not yet: renamed on a thread");
    cx.run_until_parked();
    assert!(root.join("Fotos").is_dir() && !folder.exists(), "then renamed");
    assert!(known(&app, cx, &root.join("Fotos")), "in the tree too");

    let text = root.join(NewKind::Text.default_name());
    app.update(cx, |app, cx| app.create_entry(NewKind::Text, &root, None, true, cx));
    cx.run_until_parked();
    let node = node_of(&app, cx, &text);
    app.update_in(cx, |app, window, cx| app.finish_new(node, None, window, cx));
    assert!(text.exists(), "not yet: taken away on a thread");
    cx.run_until_parked();
    assert!(!text.exists(), "then taken away");
    let _ = std::fs::remove_dir_all(&root);
}

/// While a thread reads the tree, what the scans bring waits – the window
/// does not wait for the thread – and comes once the thread is done.
#[gpui_kit::test]
fn the_tree_takes_in_nothing_while_a_thread_reads(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "reading", &["a.txt"]);
    std::fs::write(root.join("b.txt"), "b").unwrap();
    // Read again (F5): a scanner lists the folder.
    app.update(&mut cx, |app, cx| {
        let top = app.tree.clone().unwrap().whole().find_path(&root).unwrap();
        app.rescan(&[top], cx);
    });
    // A thread reads the tree – for three seconds at most.
    let handle = app.read_with(&cx, |app, _| app.tree.clone().unwrap().handle());
    let (release, released) = mpsc::channel::<()>();
    let (started, reading) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let view = handle.view();
        started.send(()).unwrap();
        let _ = released.recv_timeout(Duration::from_secs(3));
        drop(view);
    });
    reading.recv().unwrap();
    std::thread::sleep(Duration::from_millis(300)); // the listing is ready by now
    for _ in 0..5 {
        let started = Instant::now();
        tick(&mut cx);
        assert!(started.elapsed() < Duration::from_millis(1000), "a tick does not wait for the thread");
    }
    assert!(!known(&app, &mut cx, &root.join("b.txt")), "nothing came while the thread read");
    release.send(()).unwrap();
    reader.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !known(&app, &mut cx, &root.join("b.txt")) {
        assert!(Instant::now() < deadline, "b.txt comes once the thread is done");
        std::thread::sleep(Duration::from_millis(20));
        tick(&mut cx);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A file list opened: the lists in its folder are read on a thread (here
/// the window's, once it is free), then the files on it are shown.
#[gpui_kit::test]
fn a_file_list_opened_is_read_on_a_thread(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "open-list", &["a.txt", "b.txt", "c.txt"]);
    std::fs::write(root.join("1.filelist"), "a.txt\nc.txt\n").unwrap();
    app.update(&mut cx, |app, cx| {
        let top = app.tree.clone().unwrap().whole().find_path(&root).unwrap();
        app.rescan(&[top], cx);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !known(&app, &mut cx, &root.join("1.filelist")) {
        assert!(Instant::now() < deadline, "the list file is scanned");
        std::thread::sleep(Duration::from_millis(20));
        tick(&mut cx);
    }
    crate::marks::forget();
    let shown = list(&app, &mut cx).0;
    app.update_in(&mut cx, |app, window, cx| {
        let list = app.tree.clone().unwrap().whole().find_path(&root.join("1.filelist")).unwrap();
        app.activate(list, window, cx);
    });
    assert_eq!(list(&app, &mut cx).0, shown, "not yet");
    assert!(crate::marks::lists_known(&root.join("a.txt")).is_empty(), "the lists are read on a thread, not in the window");
    cx.run_until_parked();
    assert_eq!(list(&app, &mut cx).0, ["a.txt", "c.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Types `text` into the search field and asks for the search, as the
/// field does after a short pause.
fn search_for(app: &Entity<Platzwart>, cx: &mut VisualTestContext, text: &str) {
    app.update_in(cx, |app, window, cx| {
        let line = app.search_bar.read(cx).line.clone();
        line.update(cx, |input, cx| input.set_value(text, window, cx));
        app.refresh_filters(cx);
    });
}

/// The names in the active list (sorted), and how often it was built.
fn list(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> (Vec<String>, usize) {
    app.read_with(cx, |app, cx| {
        let tree = app.tree.clone().unwrap();
        let tree = tree.borrow();
        let list = app.views[app.active].table.read(cx).delegate();
        let mut names: Vec<String> = list.entries().iter().map(|&n| tree.name(n).to_string()).collect();
        names.sort();
        (names, list.rebuilds)
    })
}

fn count_from_zero(app: &Entity<Platzwart>, cx: &mut VisualTestContext) {
    app.update(cx, |app, cx| app.views[app.active].table.update(cx, |t, _| t.delegate_mut().rebuilds = 0));
}

fn hits(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> Vec<String> {
    app.read_with(cx, |app, _| {
        let tree = app.tree.clone().unwrap();
        let tree = tree.borrow();
        let mut names: Vec<String> = app.search.as_ref().map(|s| s.hits.iter().map(|&n| tree.name(n).to_string()).collect()).unwrap_or_default();
        names.sort();
        names
    })
}

/// While searching, the rename panel takes for a folder selected the
/// matches in it (at any depth), for a file the file.
#[gpui_kit::test]
fn the_folders_selected_stand_for_their_matches(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rename-matches", &["a.txt", "b.md"]);
    for file in ["x/c.txt", "x/tief/d.txt", "x/e.md", "y/f.txt"] {
        std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        std::fs::write(root.join(file), file).unwrap();
    }
    app.update(&mut cx, |app, cx| {
        let top = app.tree.clone().unwrap().whole().find_path(&root).unwrap();
        app.rescan(&[top], cx);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !known(&app, &mut cx, &root.join("y/f.txt")) || !known(&app, &mut cx, &root.join("x/tief/d.txt")) {
        assert!(Instant::now() < deadline, "scanned");
        std::thread::sleep(Duration::from_millis(20));
        tick(&mut cx);
    }
    search_for(&app, &mut cx, ".txt");
    cx.run_until_parked();
    assert_eq!(hits(&app, &mut cx), ["a.txt", "c.txt", "d.txt", "f.txt"]);
    let at = |app: &Platzwart, path: &str| app.tree.clone().unwrap().whole().find_path(&root.join(path)).unwrap();
    let paths = app.read_with(&cx, |app, cx| {
        let mut paths = app.rename_paths(&[at(app, "x"), at(app, "b.md")], cx);
        paths.sort();
        paths
    });
    assert_eq!(paths, [root.join("b.md"), root.join("x").join("c.txt"), root.join("x").join("tief").join("d.txt")]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Before deleting, what would go is gone through on a thread (a big
/// folder holds very many): the question comes once that is done.
#[gpui_kit::test]
fn the_delete_question_is_worked_out_on_a_thread(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt as _;
    let (app, mut cx, root) = app_on(cx, "delete-question", &["a.txt", "b.txt"]);
    let a = app.read_with(&cx, |app, _| app.tree.clone().unwrap().whole().find_path(&root.join("a.txt")).unwrap());
    app.update_in(&mut cx, |app, window, cx| app.ask_delete(&[a], false, window, cx));
    assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "not yet");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| window.has_active_dialog(cx)), "then asked");
    assert!(root.join("a.txt").exists(), "nothing deleted without a yes");
    let _ = std::fs::remove_dir_all(&root);
}

/// A search finds its matches on a thread: right after it is asked for,
/// the window says it is searching and still shows what it showed; then
/// the matches come, and the list is built once for them.
#[gpui_kit::test]
fn a_search_runs_on_a_thread(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "search", &["bericht.txt", "brief.txt", "notiz.md"]);
    let all = vec!["bericht.txt".to_string(), "brief.txt".into(), "notiz.md".into()];
    assert_eq!(list(&app, &mut cx).0, all);
    count_from_zero(&app, &mut cx);
    search_for(&app, &mut cx, "b");
    let summary = app.read_with(&cx, |app, _| app.search.as_ref().map(|s| s.summary.clone()).unwrap_or_default());
    assert!(summary.starts_with("Searching "), "says it is searching: {summary}");
    assert!(hits(&app, &mut cx).is_empty(), "nothing found yet");
    assert_eq!(list(&app, &mut cx), (all, 0), "the list as it was");
    cx.run_until_parked();
    assert_eq!(hits(&app, &mut cx), ["bericht.txt", "brief.txt"]);
    assert_eq!(list(&app, &mut cx), (vec!["bericht.txt".into(), "brief.txt".into()], 1), "the matches, flat, built once");
    let _ = std::fs::remove_dir_all(&root);
}

/// List 1 in the search (`&1`): the files on it are found on the search's
/// thread – the lists (files) are not read by the window – and they are
/// the matches.
#[gpui_kit::test]
fn the_files_on_lists_are_found_on_a_thread(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "lists", &["a.txt", "b.txt", "c.txt"]);
    std::fs::write(root.join("1.filelist"), "a.txt\nc.txt\n").unwrap();
    app.update(&mut cx, |app, cx| {
        let top = app.tree.clone().unwrap().whole().find_path(&root).unwrap();
        app.rescan(&[top], cx);
    });
    for _ in 0..100 {
        if known(&app, &mut cx, &root.join("1.filelist")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        tick(&mut cx);
    }
    assert!(known(&app, &mut cx, &root.join("1.filelist")));
    // Drawn, the list asked for its badges: forgotten again.
    crate::marks::forget();
    app.update(&mut cx, |app, cx| {
        app.search_bar.update(cx, |bar, cx| bar.add_chip(crate::search_chips::ChipKind::List("1".into()), cx));
        app.refresh_filters(cx);
    });
    assert!(crate::marks::lists_known(&root.join("a.txt")).is_empty(), "the lists not read by the window");
    assert!(hits(&app, &mut cx).is_empty(), "nothing found yet");
    cx.run_until_parked();
    assert_eq!(hits(&app, &mut cx), ["a.txt", "c.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// The window's size of everything (as it sees the tree), and whether the
/// index takes in nothing for now.
fn size_and_paused(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> (u64, bool) {
    app.read_with(cx, |app, cx| {
        let tree = app.tree.clone().unwrap();
        let view = tree.borrow();
        (view.node(view.root()).size, app.index.read(cx).is_paused())
    })
}

/// What exclusions leave out is worked out on a thread – the window shows
/// what it showed meanwhile, and the index takes in nothing until it is
/// given to the window's lens.
#[gpui_kit::test]
fn exclusions_are_worked_out_on_a_thread(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "exclusions", &["a.log", "bb.txt"]);
    assert_eq!(size_and_paused(&app, &mut cx), (11, false));
    let logs = platzwart_core::search::Exclusions { extensions: vec!["log".into()], ..Default::default() };
    app.update(&mut cx, |app, cx| app.apply_exclusions(logs.into(), cx));
    assert_eq!(size_and_paused(&app, &mut cx), (11, true), "as it was, the index waiting");
    cx.run_until_parked();
    assert_eq!(size_and_paused(&app, &mut cx), (6, false), "without the .log file");
    let _ = std::fs::remove_dir_all(&root);
}

/// While the index is paused, what a scan brings waits; then it comes.
#[gpui_kit::test]
fn a_paused_index_takes_in_nothing(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "paused", &["a.txt"]);
    let paused = app.read_with(&cx, |app, cx| app.index.read(cx).pause());
    std::fs::write(root.join("b.txt"), "b").unwrap();
    app.update(&mut cx, |app, cx| {
        let top = app.tree.clone().unwrap().whole().find_path(&root).unwrap();
        app.rescan(&[top], cx);
    });
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        tick(&mut cx);
    }
    assert!(!known(&app, &mut cx, &root.join("b.txt")), "waits");
    drop(paused);
    for _ in 0..100 {
        if known(&app, &mut cx, &root.join("b.txt")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        tick(&mut cx);
    }
    assert!(known(&app, &mut cx, &root.join("b.txt")), "then comes");
    let _ = std::fs::remove_dir_all(&root);
}

/// A search asked for while another still runs replaces it: what the
/// older one finds is never shown.
#[gpui_kit::test]
fn a_newer_search_replaces_one_running(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "replaced", &["bericht.txt", "brief.txt", "notiz.md"]);
    count_from_zero(&app, &mut cx);
    search_for(&app, &mut cx, "bericht");
    search_for(&app, &mut cx, "notiz");
    cx.run_until_parked();
    assert_eq!(hits(&app, &mut cx), ["notiz.md"]);
    assert_eq!(list(&app, &mut cx), (vec!["notiz.md".into()], 1), "only the newer one's matches were shown");
    let _ = std::fs::remove_dir_all(&root);
}

/// The active list's names in the order shown.
fn order(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> Vec<String> {
    app.read_with(cx, |app, cx| {
        let tree = app.tree.clone().unwrap();
        let tree = tree.borrow();
        app.views[app.active].table.read(cx).delegate().entries().iter().map(|&n| tree.name(n).to_string()).collect()
    })
}

/// Does `f` with the active list.
fn with_list<R>(app: &Entity<Platzwart>, cx: &mut VisualTestContext, f: impl FnOnce(&mut crate::file_list::FileList) -> R) -> R {
    app.update(cx, |app, cx| app.views[app.active].table.update(cx, |t, cx| {
        let result = f(t.delegate_mut());
        cx.notify();
        result
    }))
}

/// A long list is built on a thread (here: from three entries on). Shown
/// flat, it is empty until it comes; sorted anew, it shows the old order
/// until the new one comes.
#[gpui_kit::test]
fn a_long_list_is_built_on_a_thread(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "long", &["a.txt", "bb.txt", "ccc.txt"]);
    with_list(&app, &mut cx, |list| list.build_on_threads_from(3));
    count_from_zero(&app, &mut cx);
    app.update(&mut cx, |app, cx| app.toggle_flat(cx));
    assert_eq!(list(&app, &mut cx), (vec![], 1), "nothing yet: the folder's entries are not the flat list");
    assert!(with_list(&app, &mut cx, |list| list.is_building()));
    cx.run_until_parked();
    assert_eq!(order(&app, &mut cx), ["a.txt", "bb.txt", "ccc.txt"], "every file below, by name");
    assert!(!with_list(&app, &mut cx, |list| list.is_building()));
    // Largest first (the contents are the names).
    with_list(&app, &mut cx, |list| list.sort_by_title("Size"));
    assert_eq!(order(&app, &mut cx), ["a.txt", "bb.txt", "ccc.txt"], "the old order meanwhile");
    cx.run_until_parked();
    assert_eq!(order(&app, &mut cx), ["ccc.txt", "bb.txt", "a.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Asked for again while it is built – the same list, from a changed tree
/// –, a list is not dropped for the newer one (with a tree that keeps
/// changing, none would ever be done): it is shown, then built anew.
#[gpui_kit::test]
fn a_list_being_built_is_built_again_after(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "again", &["a.txt", "bb.txt", "ccc.txt"]);
    with_list(&app, &mut cx, |list| list.build_on_threads_from(3));
    app.update(&mut cx, |app, cx| app.toggle_flat(cx));
    cx.run_until_parked();
    assert_eq!(with_list(&app, &mut cx, |list| list.thread_builds()), 1);
    with_list(&app, &mut cx, |list| list.rebuild());
    with_list(&app, &mut cx, |list| list.rebuild());
    assert_eq!(with_list(&app, &mut cx, |list| list.thread_builds()), 2, "the second waits for the first");
    cx.run_until_parked();
    assert_eq!(with_list(&app, &mut cx, |list| list.thread_builds()), 3, "then built again");
    assert_eq!(order(&app, &mut cx), ["a.txt", "bb.txt", "ccc.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// The layout as it is now, and as it was written last.
fn layouts(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> (String, String) {
    app.read_with(cx, |app, cx| (app.current_layout(cx).to_text(), app.layout_saved.clone()))
}

/// The layout is written once it stays as it is for a second – dragging
/// a dock's edge writes once, after it, not at every step.
#[gpui_kit::test]
fn the_layout_is_written_once_it_settles(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "layout", &["a.txt"]);
    for _ in 0..10 {
        tick(&mut cx);
    }
    let (now, saved) = layouts(&app, &mut cx);
    assert_eq!(now, saved, "the first layout written after a second");
    app.update_in(&mut cx, |app, window, cx| app.set_panel_open(super::super::PanelKind::Console, true, window, cx));
    for _ in 0..5 {
        tick(&mut cx);
    }
    let (now, saved) = layouts(&app, &mut cx);
    assert_ne!(now, saved, "not yet");
    for _ in 0..5 {
        tick(&mut cx);
    }
    let (now, saved) = layouts(&app, &mut cx);
    assert_eq!(now, saved, "written once it stayed so for a second");
    // Changed again and the window closed at once: written as it closes.
    app.update_in(&mut cx, |app, window, cx| app.set_panel_open(super::super::PanelKind::Console, false, window, cx));
    tick(&mut cx);
    let (now, _) = layouts(&app, &mut cx);
    app.update(&mut cx, |app, _| {
        assert!(app.layout_changed.is_some(), "waits");
        assert_eq!(app.flush_layout().map(|layout| layout.to_text()), Some(now), "the layout as it is now written");
        assert!(app.flush_layout().is_none(), "once");
    });
    let _ = std::fs::remove_dir_all(&root);
}
