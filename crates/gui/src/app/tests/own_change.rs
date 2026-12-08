//! After own changes on disk the list stays still – the rows that were
//! there stay on every tick – and what came is selected (see
//! `show_change`). The whole app in a window never shown, each test on a
//! folder of its own under %TEMP%; the change itself is done on disk.

use super::app_in_window;
use crate::app::{Origin, Platzwart};
use crate::own_change::{Entries, OwnChange, since};
use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

fn tick(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(crate::app::TICK);
    cx.run_until_parked();
}

/// A fresh folder under %TEMP% with `dirs` and `files` (each holding its
/// own name), scanned, the app on it, the list showing it.
fn app_on(cx: &mut TestAppContext, name: &str, dirs: &[&str], files: &[&str]) -> (Entity<Platzwart>, VisualTestContext, PathBuf) {
    cx.update(gpui_kit::init);
    // The scan and the watcher run on threads of their own.
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for dir in dirs {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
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

/// The names in the active list, or of what is selected there.
fn shown(app: &Entity<Platzwart>, cx: &mut VisualTestContext, selected: bool) -> Vec<String> {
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

fn known(app: &Entity<Platzwart>, cx: &mut VisualTestContext, path: &Path) -> bool {
    app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(path).is_some())
}

fn names(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// Ticks until `done`, making sure – right away and on every tick – that
/// the rows `stay` are in the list.
fn until(app: &Entity<Platzwart>, cx: &mut VisualTestContext, stay: &[&str], what: &str, done: impl Fn(&mut VisualTestContext) -> bool) {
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
/// folder is read again.
#[gpui_kit::test]
fn a_paste_keeps_the_rows_and_selects_what_landed(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-paste", &["Ordner"], &["Ordner/x.txt", "a.txt", "b.txt"]);
    let cx = &mut cx;
    let earlier = SystemTime::now() - Duration::from_secs(86_400);
    std::fs::File::options().write(true).open(root.join("b.txt")).unwrap().set_modified(earlier).unwrap();

    let before = Entries::of(&root);
    std::fs::write(root.join("neu.txt"), "neu").unwrap();
    std::fs::write(root.join("b.txt"), "nachher, länger").unwrap();
    std::fs::write(root.join("Ordner/y.txt"), "y").unwrap();
    let change = since(&root, &before, &names(&["neu.txt", "b.txt", "Ordner"]));
    app.update(cx, |app, cx| app.show_change(change, cx));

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
    let (app, mut cx, root) = app_on(cx, "change-into", &["Ziel", "Quelle"], &["a.txt", "Quelle/m.txt"]);
    let cx = &mut cx;
    let dest = root.join("Ziel");
    let before = Entries::of(&dest);
    let moved: PathBuf = root.join("Quelle/m.txt");
    std::fs::rename(&moved, dest.join("m.txt")).unwrap();
    let change = OwnChange { gone: vec![moved.clone()], ..since(&dest, &before, &names(&["m.txt"])) };
    app.update(cx, |app, cx| app.show_change(change, cx));
    assert!(!known(&app, cx, &moved), "the source left the tree at once");

    until(&app, cx, &["Quelle", "Ziel", "a.txt"], "the folder pasted into is selected", |cx| shown(&app, cx, true) == ["Ziel"]);
    assert!(known(&app, cx, &dest.join("m.txt")));
    let _ = std::fs::remove_dir_all(&root);
}

/// A new file: the rows stay, it comes out selected.
#[gpui_kit::test]
fn a_new_file_keeps_the_rows(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-new", &["Ordner"], &["a.txt"]);
    let cx = &mut cx;
    app.update(cx, |app, cx| app.create_entry(crate::model::NewKind::Text, &root, "neu.txt", cx));
    until(&app, cx, &["Ordner", "a.txt"], "the new file is selected", |cx| shown(&app, cx, true) == ["neu.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Extracted here: the rows stay; the new file and the folder that was
/// there and got a file come out selected, that folder is read again.
#[gpui_kit::test]
fn an_extraction_keeps_the_rows(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-extract", &["Da"], &["a.txt", "paket.zip"]);
    let cx = &mut cx;
    std::fs::write(root.join("neu.txt"), "neu").unwrap();
    std::fs::write(root.join("Da/x.txt"), "x").unwrap();
    let done = platzwart_archive::Extracted { files: 2, bytes: 4, created: vec![root.join("neu.txt"), root.join("Da/x.txt")], skipped: Vec::new() };
    app.update(cx, |app, cx| app.finish_extract(&root.join("paket.zip"), &root, false, Ok(done), cx));

    let stay = ["Da", "a.txt", "paket.zip"];
    until(&app, cx, &stay, "what it made is selected", |cx| shown(&app, cx, true) == ["Da", "neu.txt"]);
    until(&app, cx, &stay, "the folder it went into is read again", |cx| known(&app, cx, &root.join("Da/x.txt")));
    let _ = std::fs::remove_dir_all(&root);
}

/// Renamed many: each row takes its new name in place – at once, the
/// entry stays the same – and comes out selected.
#[gpui_kit::test]
fn renamed_in_place(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-rename", &[], &["a.txt", "b.txt", "c.txt"]);
    let cx = &mut cx;
    let a = app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(&root.join("a.txt")).unwrap());
    std::fs::rename(root.join("a.txt"), root.join("z.txt")).unwrap();
    let applied = platzwart_core::rename::Applied { moved: vec![(root.join("a.txt"), root.join("z.txt"))], ..Default::default() };
    app.update(cx, |app, cx| app.renamed(applied, cx));
    assert_eq!(shown(&app, cx, false), ["b.txt", "c.txt", "z.txt"], "renamed at once");
    let still = app.read_with(cx, |app, cx| app.views[app.active].table.read(cx).delegate().entries().contains(&a));
    assert!(still, "the same row, with its new name");
    until(&app, cx, &["b.txt", "c.txt", "z.txt"], "the renamed one is selected", |cx| shown(&app, cx, true) == ["z.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Undoing a move into a folder: the rows stay, the entry is back and
/// selected, and gone from the folder it was in – both folders listed
/// again at once.
#[gpui_kit::test]
fn an_undone_move_keeps_the_rows(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-undo", &["Unter"], &["b.txt", "Unter/a.txt"]);
    let cx = &mut cx;
    app.update(cx, |app, _| app.history.push("Move".into(), crate::undo::moved(vec![(root.join("a.txt"), root.join("Unter/a.txt"))])));
    app.update_in(cx, |app, window, cx| app.undo_last(window, cx));

    until(&app, cx, &["Unter", "b.txt"], "what went back is selected", |cx| shown(&app, cx, true) == ["a.txt"]);
    until(&app, cx, &["Unter", "b.txt"], "gone from the folder it was in", |cx| !known(&app, cx, &root.join("Unter/a.txt")));
    let _ = std::fs::remove_dir_all(&root);
}

/// An undo that fails is not lost: what did not go back stays to be
/// undone again – and what did go back does not.
#[gpui_kit::test]
fn an_undo_that_fails_stays(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-undo-fails", &["Unter"], &["Unter/b.txt"]);
    let cx = &mut cx;
    // "a.txt" is no longer where it was moved; "b.txt" is.
    let pairs = vec![(root.join("a.txt"), root.join("Unter/a.txt")), (root.join("b.txt"), root.join("Unter/b.txt"))];
    app.update(cx, |app, _| app.history.push("Move".into(), crate::undo::moved(pairs)));
    app.update_in(cx, |app, window, cx| app.undo_last(window, cx));
    assert!(root.join("b.txt").is_file());
    let message = app.read_with(cx, |app, _| app.message.as_ref().map(|m| m.to_string())).unwrap_or_default();
    assert!(message.contains("a.txt"), "{message}");
    let left = app.update(cx, |app, _| app.history.pop());
    let Some((label, crate::undo::Entry::Moved(left))) = left else { panic!("the undo is gone") };
    assert_eq!((label.as_str(), left.moved), ("Move", vec![(root.join("a.txt"), root.join("Unter/a.txt"))]));
    let _ = std::fs::remove_dir_all(&root);
}

/// Back to another drive (here: the same, through the same way): the
/// shell moves it, in the background; what went back is selected, and
/// what did not stays to be undone again.
#[gpui_kit::test]
fn back_to_another_drive_through_the_shell(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-undo-drive", &["Unter"], &["Unter/a.txt", "b.txt"]);
    let cx = &mut cx;
    let pairs = vec![(root.join("Unter/a.txt"), root.join("a.txt")), (root.join("Unter/weg.txt"), root.join("weg.txt"))];
    app.update(cx, |app, cx| app.move_back("Move".into(), pairs, cx));

    until(&app, cx, &["Unter", "b.txt"], "what went back is selected", |cx| shown(&app, cx, true) == ["a.txt"]);
    assert!(!root.join("Unter/a.txt").exists());
    let left = app.update(cx, |app, _| app.history.pop());
    let Some((_, crate::undo::Entry::Moved(left))) = left else { panic!("what did not go back is gone") };
    assert_eq!(left.moved, [(root.join("weg.txt"), root.join("Unter/weg.txt"))]);
    let _ = std::fs::remove_dir_all(&root);
}
