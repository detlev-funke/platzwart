use super::app_in_window;
use crate::app::Origin;
use crate::landed::{Entries, since};
use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

fn tick(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(crate::app::TICK);
    cx.run_until_parked();
}

/// The names in the active list, or of what is selected there.
fn shown(app: &Entity<crate::app::Platzwart>, cx: &mut VisualTestContext, selected: bool) -> Vec<String> {
    app.read_with(cx, |app, cx| {
        let tree = app.tree.clone().unwrap();
        let tree = tree.borrow();
        let list = app.views[app.active].table.read(cx).delegate();
        let nodes = if selected { list.selection() } else { list.entries().to_vec() };
        let mut names: Vec<String> = nodes.into_iter().map(|n| tree.name(n).to_string()).collect();
        names.sort();
        names
    })
}

fn known(app: &Entity<crate::app::Platzwart>, cx: &mut VisualTestContext, path: &Path) -> bool {
    app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(path).is_some())
}

fn names(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// Ticks until `done`, making sure on every tick that the rows there were
/// before stay in the list.
fn until(app: &Entity<crate::app::Platzwart>, cx: &mut VisualTestContext, stay: &[&str], what: &str, done: impl Fn(&mut VisualTestContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let list = shown(app, cx, false);
        for name in stay {
            assert!(list.iter().any(|n| n == name), "{name} stays in the list meanwhile: {list:?}");
        }
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: {:?} selected", shown(app, cx, true));
        std::thread::sleep(Duration::from_millis(20));
        tick(cx);
    }
}

/// After a paste into the folder shown, the rows that were there stay
/// (it is listed again, not read anew), and what is new, the file written
/// over and the folder pasted into come out selected; what is in that
/// folder is read again (the whole app in a window never shown, on a
/// folder of its own under %TEMP%; the paste is done on disk).
#[gpui_kit::test]
fn a_paste_keeps_the_rows_and_selects_what_landed(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-landed-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("Ordner")).unwrap();
    std::fs::write(root.join("Ordner/x.txt"), "x").unwrap();
    std::fs::write(root.join("a.txt"), "a").unwrap();
    std::fs::write(root.join("b.txt"), "vorher").unwrap();
    let earlier = SystemTime::now() - Duration::from_secs(86_400);
    std::fs::File::options().write(true).open(root.join("b.txt")).unwrap().set_modified(earlier).unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let (top, a) = (tree.find_path(&root).unwrap(), tree.find_path(&root.join("a.txt")).unwrap());
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| {
        app.open_folder(top, Origin::Other, window, cx);
        app.views[app.active].table.update(cx, |t, _| t.delegate_mut().select_only(a));
    });
    tick(cx);

    let before = Entries::of(&root);
    std::fs::write(root.join("neu.txt"), "neu").unwrap();
    std::fs::write(root.join("b.txt"), "nachher, länger").unwrap();
    std::fs::write(root.join("Ordner/y.txt"), "y").unwrap();
    let landed = since(&root, &before, &names(&["neu.txt", "b.txt", "Ordner"]));
    app.update(cx, |app, cx| app.show_landed(top, landed, &[], cx));

    let stay = ["Ordner", "a.txt", "b.txt"];
    until(&app, cx, &stay, "what landed is selected", |cx| shown(&app, cx, true) == ["Ordner", "b.txt", "neu.txt"]);
    until(&app, cx, &stay, "the folder pasted into is read again", |cx| known(&app, cx, &root.join("Ordner/y.txt")));
    assert_eq!(shown(&app, cx, false), ["Ordner", "a.txt", "b.txt", "neu.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Pasted into a folder the list shows (its context menu): that folder
/// comes out selected. Moved there from another folder: the source
/// leaves the tree at once.
#[gpui_kit::test]
fn pasted_into_a_folder_in_the_list_selects_it(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-landed-into-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for dir in ["Ziel", "Quelle"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("a.txt"), "a").unwrap();
    std::fs::write(root.join("Quelle/m.txt"), "m").unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let (top, ziel) = (tree.find_path(&root).unwrap(), tree.find_path(&root.join("Ziel")).unwrap());
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| app.open_folder(top, Origin::Other, window, cx));
    tick(cx);

    let dest = root.join("Ziel");
    let before = Entries::of(&dest);
    let moved: PathBuf = root.join("Quelle/m.txt");
    std::fs::rename(&moved, dest.join("m.txt")).unwrap();
    let landed = since(&dest, &before, &names(&["m.txt"]));
    app.update(cx, |app, cx| app.show_landed(ziel, landed, std::slice::from_ref(&moved), cx));
    assert!(!known(&app, cx, &moved), "the source left the tree at once");

    until(&app, cx, &["Quelle", "Ziel", "a.txt"], "the folder pasted into is selected", |cx| shown(&app, cx, true) == ["Ziel"]);
    assert!(known(&app, cx, &dest.join("m.txt")));
    let _ = std::fs::remove_dir_all(&root);
}
