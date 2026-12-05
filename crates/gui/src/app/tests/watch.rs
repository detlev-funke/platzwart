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
