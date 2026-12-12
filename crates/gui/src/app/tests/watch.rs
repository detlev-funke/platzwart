use super::app_in_window;
use crate::app::Origin;
use gpui_kit::{TestAppContext, VisualTestContext};
use std::time::{Duration, Instant};

fn tick(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(crate::app::TICK);
    cx.run_until_parked();
}

/// A folder made outside the app shows up in the list by itself, with
/// what is in it – also while what lies below its folder is still being
/// scanned – and the selection stays (the whole app in a window never
/// shown, on a folder of its own under %TEMP%, the real watcher).
#[gpui_kit::test]
fn a_new_folder_shows_up_by_itself(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The watcher and the scan run on threads of their own.
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-watch-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("big")).unwrap();
    std::fs::write(root.join("b.txt"), "x").unwrap();
    let mut tree = platzwart_core::scan(&root).unwrap();
    let (top, b) = (tree.find_path(&root).unwrap(), tree.find_path(&root.join("b.txt")).unwrap());
    // "big" is still being scanned: the folder above it is not complete.
    let big = tree.find_path(&root.join("big")).unwrap();
    tree.reset_dir(big).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| {
        app.open_folder(top, Origin::Other, window, cx);
        app.views[app.active].table.update(cx, |t, _| t.delegate_mut().select_only(b));
    });
    // Watched from the next tick on.
    tick(cx);

    std::fs::create_dir_all(root.join("neu/drin")).unwrap();
    std::fs::write(root.join("neu/drin/c.txt"), "abc").unwrap();
    let shown = |cx: &mut VisualTestContext, selected: bool| {
        app.read_with(cx, |app, cx| {
            let tree = app.tree.clone().unwrap();
            let tree = tree.borrow();
            let list = app.views[app.active].table.read(cx).delegate();
            let nodes = if selected { list.selection() } else { list.entries().to_vec() };
            nodes.into_iter().map(|n| tree.name(n).to_string()).collect::<Vec<_>>()
        })
    };
    let until = Instant::now() + Duration::from_secs(10);
    while !shown(cx, false).contains(&"neu".to_string()) {
        assert!(Instant::now() < until, "the new folder shows up: {:?}", shown(cx, false));
        std::thread::sleep(Duration::from_millis(50));
        tick(cx);
    }
    let inside = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(&root.join("neu/drin/c.txt")).is_some())
    };
    while !inside(cx) {
        assert!(Instant::now() < until, "what is in it is read");
        std::thread::sleep(Duration::from_millis(20));
        tick(cx);
    }
    assert_eq!(shown(cx, true), ["b.txt"], "the selection stays");
    let _ = std::fs::remove_dir_all(&root);
}

/// Watched whole, as a drive is: what another program makes deep down, in
/// folders no window shows, comes into the tree and into the search by
/// name that is on; what it deletes leaves both; a folder it renames
/// keeps what is known below it (on macOS it is read anew).
#[gpui_kit::test]
fn made_deep_down_it_is_found(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The watcher and the listings run on threads of their own.
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-watch-deep-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("a/b/c")).unwrap();
    std::fs::write(root.join("a/b/alt.txt"), "x").unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let top = tree.find_path(&root).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update(cx, |app, cx| app.index.update(cx, |index, _| index.follow_whole(vec![root.clone()], Vec::new(), Vec::new())));
    app.update_in(cx, |app, window, cx| {
        app.open_folder(top, Origin::Other, window, cx);
        let line = app.search_bar.read(cx).line.clone();
        line.update(cx, |input, cx| input.set_value("bericht", window, cx));
        app.refresh_filters(cx);
    });
    tick(cx);
    let hits = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, _| {
            let tree = app.tree.clone().unwrap();
            let tree = tree.borrow();
            let mut names: Vec<String> = app.search.as_ref().unwrap().hits.iter().map(|&n| tree.name(n).to_string()).collect();
            names.sort();
            names
        })
    };
    let find = |cx: &mut VisualTestContext, path: &str| app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(&root.join(path)));
    let until = |cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&mut VisualTestContext) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done(cx) {
            assert!(Instant::now() < deadline, "{what}: {:?}", hits(cx));
            std::thread::sleep(Duration::from_millis(50));
            tick(cx);
        }
    };
    assert!(hits(cx).is_empty());

    std::fs::write(root.join("a/b/c/bericht.txt"), "neu").unwrap();
    std::fs::create_dir_all(root.join("a/neu/tiefer")).unwrap();
    std::fs::write(root.join("a/neu/tiefer/bericht 2.txt"), "neu").unwrap();
    until(cx, "found by the search", &|cx| hits(cx) == ["bericht 2.txt", "bericht.txt"]);

    std::fs::remove_file(root.join("a/b/c/bericht.txt")).unwrap();
    until(cx, "gone from the search", &|cx| hits(cx) == ["bericht 2.txt"]);
    assert_eq!(find(cx, "a/b/c/bericht.txt"), None);

    let neu = find(cx, "a/neu").unwrap();
    std::fs::rename(root.join("a/neu"), root.join("a/umbenannt")).unwrap();
    if cfg!(target_os = "macos") {
        // macOS only tells that something happened in "a" (see
        // `Change::Renamed`): that is listed again, the folder under its
        // new name read whole.
        until(cx, "listed again", &|cx| {
            find(cx, "a/neu").is_none() && find(cx, "a/umbenannt/tiefer/bericht 2.txt").is_some() && hits(cx) == ["bericht 2.txt"]
        });
    } else {
        until(cx, "renamed in place", &|cx| find(cx, "a/umbenannt") == Some(neu));
    }
    assert!(find(cx, "a/umbenannt/tiefer/bericht 2.txt").is_some(), "what is below it stays");
    assert_eq!(hits(cx), ["bericht 2.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// On a drive not watched whole (Linux, a USB drive on Windows): what
/// another program made deep down comes into the tree once a folder above
/// it is opened – that one is compared with the disk, with everything
/// below it.
#[gpui_kit::test]
fn opened_it_is_compared_with_the_disk(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The comparison and the listings run on threads of their own.
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-watch-opened-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::write(root.join("a/b/alt.txt"), "x").unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let (top, a) = (tree.find_path(&root).unwrap(), tree.find_path(&root.join("a")).unwrap());
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update(cx, |app, cx| app.index.update(cx, |index, _| index.follow_whole(Vec::new(), vec![root.clone()], Vec::new())));
    app.update_in(cx, |app, window, cx| app.open_folder(top, Origin::Other, window, cx));
    tick(cx);
    // Opened, it is compared with the disk on a thread: done before the
    // change, or the comparison could still find it.
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.read_with(cx, |app, cx| app.index.read(cx).comparing()) {
        assert!(Instant::now() < deadline, "the folder opened is compared");
        std::thread::sleep(Duration::from_millis(20));
        tick(cx);
    }
    // Folder times count in seconds: made in a later one.
    std::thread::sleep(Duration::from_millis(1100));
    std::fs::write(root.join("a/b/neu.txt"), "neu").unwrap();
    let known = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(&root.join("a/b/neu.txt")).is_some())
    };
    for _ in 0..10 {
        tick(cx);
    }
    assert!(!known(cx), "nothing watches down there");

    app.update_in(cx, |app, window, cx| app.open_folder(a, Origin::Other, window, cx));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !known(cx) {
        assert!(Instant::now() < deadline, "found once the folder above it is opened");
        std::thread::sleep(Duration::from_millis(50));
        tick(cx);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A file another program writes shows beside the recent folders ("Recently
/// changed"; the temporary folder, where the test's folder is, taken for
/// the user's) and, once the Changes panel is open, in it – counted from the opening
/// on. Shown from there, its folder opens with it selected. The panel
/// closed, nothing is counted any more (the whole app, the real watcher).
#[gpui_kit::test]
fn a_changed_file_is_shown_and_counted(cx: &mut TestAppContext) {
    use crate::app::PanelKind;
    use crate::folder_tree::FolderEvent;
    use platzwart_core::activity::Activity;
    use std::path::{Path, PathBuf};
    cx.update(gpui_kit::init);
    // The watcher and the scan run on threads of their own.
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-changed-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("unter")).unwrap();
    std::fs::write(root.join("unter/a.txt"), "alt").unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let (top, unter) = (tree.find_path(&root).unwrap(), tree.find_path(&root.join("unter")).unwrap());
    let a = tree.find_path(&root.join("unter/a.txt")).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    cx.update(|_, cx| crate::changes::set_places(platzwart_core::activity::SystemPlaces::new(Vec::new(), None), cx));
    // Watched whole, as a drive is.
    app.update(cx, |app, cx| app.index.update(cx, |index, _| index.follow_whole(vec![root.clone()], Vec::new(), Vec::new())));
    app.update_in(cx, |app, window, cx| {
        app.open_folder(top, Origin::Other, window, cx);
        app.set_panel_open(PanelKind::Changes, true, window, cx);
    });
    tick(cx);
    let is_a = |path: &Path| path.ends_with(Path::new("unter").join("a.txt")) && path.starts_with(&root);
    let counted = |cx: &mut VisualTestContext| -> Vec<PathBuf> {
        app.read_with(cx, |app, cx| app.changes.read(cx).table().read(cx).delegate().paths())
    };
    let shown_beside = |cx: &mut VisualTestContext| app.read_with(cx, |app, cx| app.folders.read(cx).changed().iter().any(|r| is_a(&r.path)));
    let until = |cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&mut VisualTestContext) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done(cx) {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(50));
            // The index's tick, and the panel's second.
            tick(cx);
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
    };
    assert!(!counted(cx).iter().any(|p| is_a(p)));

    std::fs::write(root.join("unter/a.txt"), "neu und länger").unwrap();
    until(cx, "beside the recent folders", &|cx| shown_beside(cx));
    until(cx, "counted in the panel", &|cx| counted(cx).iter().any(|p| is_a(p)));

    // Shown from there: its folder, the file selected.
    let path = app.read_with(cx, |app, cx| app.folders.read(cx).changed().iter().find(|r| is_a(&r.path)).unwrap().path.clone());
    app.update(cx, |app, cx| app.folders.update(cx, |_, cx| cx.emit(FolderEvent::ShowFile(path))));
    until(cx, "selected in its folder", &|cx| {
        app.read_with(cx, |app, cx| app.current == unter && app.views[app.active].table.read(cx).delegate().selection() == [a])
    });

    // Left out from the menu beside the recent folders: gone from the panel.
    let path = app.read_with(cx, |app, cx| app.folders.read(cx).changed().iter().find(|r| is_a(&r.path)).map(|r| r.path.clone()));
    let path = path.unwrap_or_else(|| root.join("unter").join("a.txt"));
    app.update(cx, |app, cx| app.folders.update(cx, |_, cx| cx.emit(FolderEvent::Exclude { path, folder: false })));
    cx.run_until_parked();
    assert!(!counted(cx).iter().any(|p| is_a(p)), "left out");
    assert!(cx.update(|_, cx| crate::changes::options(cx).own), "the own filter on");

    // Closed: no more counting.
    app.update_in(cx, |app, window, cx| app.set_panel_open(PanelKind::Changes, false, window, cx));
    let activity = app.read_with(cx, |app, cx| app.index.read(cx).activity().clone());
    assert!(Activity::lock(&activity).log_since().is_none(), "the log is dropped");
    assert!(counted(cx).is_empty());
    let _ = std::fs::remove_dir_all(&root);
}
