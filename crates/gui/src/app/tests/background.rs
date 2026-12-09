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
