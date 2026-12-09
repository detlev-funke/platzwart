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
