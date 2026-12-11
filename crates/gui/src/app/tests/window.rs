use super::app_in_window;
use crate::app::{Origin, Platzwart};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{Entity, Focusable as _, TestAppContext, VisualTestContext};
use platzwart_core::search::Exclusions;
use std::path::PathBuf;

/// `fotos/a.log` (100), `fotos/b.txt` (10), `c.txt` (1), read into a
/// tree (the files are gone again).
fn sample(name: &str) -> (platzwart_core::FsTree, PathBuf) {
    let root = std::env::temp_dir().join(format!("platzwart-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (file, size) in [("fotos/a.log", 100), ("fotos/b.txt", 10), ("c.txt", 1)] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; size]).unwrap();
    }
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    (tree, root)
}

/// The titles of the active list's columns that show a sort arrow, as
/// drawn now.
fn sort_arrows(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> Vec<String> {
    use gpui_kit::test::TestWindowExt as _;
    let table = app.read_with(cx, |app, _| app.views[app.active].table.clone());
    let titles = table.read_with(cx, |t, cx| t.headers(cx));
    cx.update(|window, cx| {
        window.render_frame(cx);
        let mut shown = Vec::new();
        for (ix, title) in titles.iter().enumerate() {
            for icon in window.find_all(("icon-sort", ix)) {
                if icon.visible() {
                    shown.push(title.clone());
                }
            }
        }
        shown
    })
}

/// Into another folder: the arrow in the list's head shows how that
/// folder is sorted – each keeps its own – not how the one left was.
#[gpui_kit::test]
fn the_head_shows_how_the_folder_entered_is_sorted(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (tree, root) = sample("sort-head");
    let (top, fotos) = (tree.find_path(&root).unwrap(), tree.find_path(&root.join("fotos")).unwrap());
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| app.open_folder(top, Origin::Other, window, cx));
    cx.run_until_parked();
    assert_eq!(sort_arrows(&app, cx), [tr!("Name")], "a folder starts by name");
    // Sorted by size there, as a click on the title does.
    let table = app.read_with(cx, |app, _| app.views[app.active].table.clone());
    table.update(cx, |t, cx| {
        t.delegate_mut().sort_by_title(tr!("Size"));
        t.delegate().remember_sort();
        t.refresh(cx);
    });
    assert_eq!(sort_arrows(&app, cx), [tr!("Size")]);

    app.update_in(cx, |app, window, cx| app.open_folder(fotos, Origin::Other, window, cx));
    cx.run_until_parked();
    assert_eq!(sort_arrows(&app, cx), [tr!("Name")], "another folder starts afresh: by name, and the head says so");
    app.update_in(cx, |app, window, cx| app.go_up(window, cx));
    cx.run_until_parked();
    assert_eq!(sort_arrows(&app, cx), [tr!("Size")], "back: by size, as chosen there");
    app.update_in(cx, |app, window, cx| app.add_file_view(window, cx));
    cx.run_until_parked();
    let (views, active) = app.read_with(cx, |app, _| (app.views.len(), app.active));
    assert_eq!((views, active), (2, 1), "a second list, the active one");
    assert_eq!(sort_arrows(&app, cx), [tr!("Size")], "another list on the folder: by size too, and its head says so");
}

/// The Platzwart in each window open.
fn apps(cx: &mut TestAppContext) -> Vec<Entity<Platzwart>> {
    let windows = cx.update(|cx| cx.windows());
    windows
        .into_iter()
        .filter_map(|w| {
            cx.update(|cx| w.update(cx, |_, window, cx| gpui_kit::base::Root::read(window, cx).view().clone().downcast::<Platzwart>().ok()))
                .ok()
                .flatten()
        })
        .collect()
}

/// What a window sees of everything: its size.
fn size(app: &Entity<Platzwart>, cx: &mut TestAppContext) -> u64 {
    app.read_with(cx, |app, _| {
        let tree = app.tree.as_ref().expect("a tree").borrow();
        tree.node(tree.root()).size
    })
}

/// Two windows on one index: each leaves out what it wants, both see
/// what one of them deleted, a new tree reaches both, and a window
/// closed gives its lens back.
#[gpui_kit::test]
fn windows_share_the_index(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (tree, root) = sample("windows");
    let (first, mut first_cx) = app_in_window(cx, tree);
    let second = cx.update(|cx| crate::app_window::open(None, None, None, cx)).expect("a second window");
    cx.run_until_parked();
    let (lens, other_lens) = (first.read_with(cx, |a, _| a.lens), second.read_with(cx, |a, _| a.lens));
    assert_ne!(lens, other_lens, "a lens each");
    assert!(first.read_with(cx, |a, _| a.index.clone()) == second.read_with(cx, |a, _| a.index.clone()), "one index");
    assert_eq!((size(&first, cx), size(&second, cx)), (111, 111));

    first.update(&mut first_cx, |app, cx| app.apply_exclusions(Exclusions { extensions: vec!["log".into()], ..Default::default() }.into(), cx));
    cx.run_until_parked();
    assert_eq!((size(&first, cx), size(&second, cx)), (11, 111), "the exclusions of the first only");

    first.update_in(&mut first_cx, |app, window, cx| app.deleted(vec![root.join("c.txt")], Vec::new(), Ok(()), false, 0, false, window, cx));
    assert_eq!((size(&first, cx), size(&second, cx)), (10, 110), "deleted in one, gone in both");

    // All drives read anew (here: another tree): both windows take it,
    // the first with its exclusions.
    let (again, _) = sample("windows-again");
    let index = first.read_with(cx, |a, _| a.index.clone());
    index.update(cx, |index, cx| index.replace(again, cx));
    cx.run_until_parked();
    assert_eq!((size(&first, cx), size(&second, cx)), (11, 111), "the new tree in both");

    // The first window closes: its lens goes (seen through it, nothing
    // is left out any more).
    drop(first);
    first_cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(apps(cx).len(), 1);
    let whole = index.read_with(cx, |index, _| {
        let tree = index.tree(lens);
        let tree = tree.borrow();
        tree.node(tree.root()).size
    });
    assert_eq!(whole, 111, "the lens of the closed window is gone");
}

/// LocalSend is one for all windows: an offer is asked about and a note
/// shown in the window in front only, what a send brings in the window
/// that sent; the window in front gone, another takes over.
#[gpui_kit::test]
fn localsend_is_shared(cx: &mut TestAppContext) {
    use crate::nearby::NearbyEvent;
    cx.update(gpui_kit::init);
    let (tree, _) = sample("localsend");
    let (first, mut first_cx) = app_in_window(cx, tree);
    let second = cx.update(|cx| crate::app_window::open(None, None, None, cx)).expect("a second window");
    cx.run_until_parked();
    let nearby = first.read_with(cx, |a, _| a.nearby.clone());
    assert!(nearby == second.read_with(cx, |a, _| a.nearby.clone()), "one LocalSend");
    let first_window = first_cx.update(|window, _| window.window_handle());
    let second_window = cx.update(|cx| cx.windows()).into_iter().find(|w| *w != first_window).expect("its window");
    let mut second_cx = VisualTestContext::from_window(second_window, cx);
    let messages = |cx: &mut TestAppContext| {
        let message = |app: &Entity<Platzwart>, cx: &mut TestAppContext| app.read_with(cx, |a, _| a.message.as_ref().map(|m| m.to_string()));
        (message(&first, cx), message(&second, cx))
    };
    let dialogs = |first_cx: &mut VisualTestContext, second_cx: &mut VisualTestContext| {
        let open = |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            cx.update(|window, cx| window.has_active_dialog(cx))
        };
        (open(first_cx), open(second_cx))
    };

    // The second came to the front last.
    cx.update(|cx| crate::app_window::activated(second_window, cx));
    nearby.update(cx, |_, cx| cx.emit(NearbyEvent::Message { text: "received".into(), to: None }));
    cx.run_until_parked();
    assert_eq!(messages(cx), (None, Some("received".into())), "in front only");
    let from: platzwart_localsend::DeviceInfo =
        serde_json::from_value(serde_json::json!({ "alias": "Handy", "fingerprint": "f" })).expect("a device");
    nearby.update(cx, |_, cx| cx.emit(NearbyEvent::Offer(platzwart_localsend::Offer { id: 1, from, files: vec![("a.jpg".into(), 5)] })));
    assert_eq!(dialogs(&mut first_cx, &mut second_cx), (false, true), "asked once, in front");
    // It comes unasked, maybe while typing: Enter declines.
    second_cx.simulate_keystrokes("enter");
    second_cx.run_until_parked();
    assert!(!second_cx.update(|window, cx| window.has_active_dialog(cx)));
    assert_eq!(nearby.read_with(cx, |n, _| n.answers.borrow().clone()), [(1, false)]);

    // What a send brings: in the window that sent.
    nearby.update(cx, |_, cx| cx.emit(NearbyEvent::Message { text: "sent".into(), to: Some(first_window) }));
    cx.run_until_parked();
    assert_eq!(messages(cx), (Some("sent".into()), Some("received".into())));

    // The window in front closes: the other one takes over.
    drop(second);
    second_cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    nearby.update(cx, |_, cx| cx.emit(NearbyEvent::Message { text: "again".into(), to: None }));
    cx.run_until_parked();
    assert_eq!(first.read_with(cx, |a, _| a.message.as_ref().map(|m| m.to_string())), Some("again".into()));
}

/// Ctrl+N opens another window, like Explorer on the folder shown.
#[gpui_kit::test]
fn ctrl_n_opens_another_window_on_the_folder(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (tree, root) = sample("ctrl-n");
    let fotos = tree.find_path(&root.join("fotos")).unwrap();
    let (app, mut window_cx) = app_in_window(cx, tree);
    app.update_in(&mut window_cx, |app, window, cx| {
        app.open_folder(fotos, Origin::Other, window, cx);
        window.focus(&app.views[app.active].panel.focus_handle(cx), cx);
    });
    window_cx.run_until_parked();
    let first_window = window_cx.update(|window, _| window.window_handle());
    window_cx.simulate_keystrokes("ctrl-n");
    cx.run_until_parked();
    let apps = apps(cx);
    assert_eq!(apps.len(), 2, "a second window");
    let new = apps.into_iter().find(|a| a != &app).expect("the new one");
    // It opens the folder once its tick found it, on the next frame.
    let new_window = cx.update(|cx| cx.windows()).into_iter().find(|w| *w != first_window).expect("its window");
    let mut new_cx = VisualTestContext::from_window(new_window, cx);
    new_cx.executor().advance_clock(crate::app::TICK * 2);
    new_cx.update(|window, _| window.refresh());
    new_cx.run_until_parked();
    assert_eq!(new.read_with(cx, |a, _| a.current), fotos, "on the folder shown");
}
