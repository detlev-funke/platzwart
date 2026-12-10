//! After own changes on disk the list stays still – the rows that were
//! there stay on every tick – and what came is selected (see
//! `show_change`). The whole app in a window never shown, each test on a
//! folder of its own under %TEMP%; the change itself is done on disk.

use super::app_in_window;
use crate::app::{Origin, Platzwart};
use crate::own_change::{Entries, OwnChange, since};
use gpui_kit::{Entity, Focusable as _, TestAppContext, VisualTestContext};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub(super) fn tick(cx: &mut VisualTestContext) {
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
pub(super) fn until(app: &Entity<Platzwart>, cx: &mut VisualTestContext, stay: &[&str], what: &str, done: impl Fn(&mut VisualTestContext) -> bool) {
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
    app.update(cx, |app, cx| app.create_entry(crate::model::NewKind::Text, &root, Some("neu.txt"), false, cx));
    until(&app, cx, &["Ordner", "a.txt"], "the new file is selected", |cx| shown(&app, cx, true) == ["neu.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// "New": made at once under a free name, then named in place – what is
/// typed and Enter rename it, still one step to undo; Escape takes it
/// away again, its step too, but not once something is in it. For a
/// folder not shown the list goes there first; in tiles the name is
/// edited in the tile.
#[gpui_kit::test]
fn new_entries_are_named_in_place(cx: &mut TestAppContext) {
    use crate::model::NewKind;
    let (app, mut cx, root) = app_on(cx, "new-named", &["Ordner"], &["a.txt"]);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| window.focus(&app.views[app.active].panel.focus_handle(cx), cx));
    let editing = |cx: &mut VisualTestContext| app.read_with(cx, |app, cx| app.views[app.active].table.read(cx).delegate().is_editing());
    let message = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.message.as_ref().map(|m| m.to_string()));
    let made = |kind: NewKind| root.join(kind.default_name());

    // Ctrl+Shift+N: a folder, there at once; typed over and Enter.
    cx.simulate_keystrokes("ctrl-shift-n");
    assert!(made(NewKind::Folder).is_dir(), "made at once");
    until(&app, cx, &["Ordner", "a.txt"], "its name edited in place", |cx| editing(cx));
    cx.simulate_input("Fotos");
    cx.simulate_keystrokes("enter");
    until(&app, cx, &["Ordner", "a.txt"], "named", |cx| shown(&app, cx, false) == ["Fotos", "Ordner", "a.txt"]);
    assert!(root.join("Fotos").is_dir() && !made(NewKind::Folder).exists() && !editing(cx));
    let (label, entry) = app.update(cx, |app, _| app.history.pop()).expect("a step to undo");
    assert!(label == tr!("New") && matches!(&entry, crate::undo::Entry::Created(paths) if *paths == [root.join("Fotos")]), "{label}");
    assert!(app.update(cx, |app, _| app.history.pop()).is_none(), "one step only");

    // Ctrl+Alt+N: a text file; typed into, then Escape: gone again.
    cx.simulate_keystrokes("ctrl-alt-n");
    until(&app, cx, &["Fotos", "Ordner", "a.txt"], "a text file to name", |cx| editing(cx));
    assert!(made(NewKind::Text).is_file());
    cx.simulate_input("Notiz");
    cx.simulate_keystrokes("escape");
    until(&app, cx, &["Fotos", "Ordner", "a.txt"], "taken away", |cx| shown(&app, cx, false) == ["Fotos", "Ordner", "a.txt"]);
    assert!(!made(NewKind::Text).exists() && !root.join("Notiz.txt").exists() && !editing(cx));
    assert!(app.read_with(cx, |app, _| app.history.last_label().is_none()), "its step went too");
    assert_eq!(message(cx), None);

    // Something put into it meanwhile: Escape leaves it – folder and file.
    for (keys, kind) in [("ctrl-shift-n", NewKind::Folder), ("ctrl-alt-n", NewKind::Text)] {
        cx.simulate_keystrokes(keys);
        until(&app, cx, &["Fotos", "Ordner", "a.txt"], "one more to name", |cx| editing(cx));
        match kind {
            NewKind::Folder => std::fs::write(made(kind).join("drin.txt"), "x").unwrap(),
            _ => std::fs::write(made(kind), "Text").unwrap(),
        }
        cx.simulate_keystrokes("escape");
        tick(cx);
        assert!(made(kind).exists() && !editing(cx), "{kind:?} stays");
        assert!(message(cx).is_some_and(|m| m.contains(kind.default_name())), "{:?}", message(cx));
        assert!(app.read_with(cx, |app, _| app.history.last_label() == Some(tr!("New"))), "its step stays");
    }

    // "New" in a folder not shown (the folder tree's menu): the list goes
    // there; in tiles, typed over in the tile, Enter.
    let ordner = app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(&root.join("Ordner")).unwrap());
    app.update_in(cx, |app, window, cx| app.new_entry_in(NewKind::Json, ordner, window, cx));
    app.update(cx, |app, cx| {
        app.views[app.active].table.update(cx, |t, cx| {
            t.delegate_mut().choose_tiles(true);
            cx.notify();
        })
    });
    until(&app, cx, &[], "named in the tile", |cx| editing(cx));
    assert!(app.read_with(cx, |app, cx| app.current == ordner && app.views[app.active].table.read(cx).delegate().shows_tiles()));
    cx.simulate_input("Daten");
    cx.simulate_keystrokes("enter");
    until(&app, cx, &[], "named", |cx| shown(&app, cx, false) == ["Daten.json"]);
    assert_eq!(std::fs::read_to_string(root.join("Ordner/Daten.json")).unwrap(), "{}\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// "New" while a search shows its matches flat: the search and its
/// filters go aside, the folder is shown and the new entry named there;
/// Escape takes it away, Escape again brings the search back.
#[gpui_kit::test]
fn new_puts_the_search_aside(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "new-search", &["Ordner"], &["a.txt", "Ordner/b.txt"]);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| {
        let line = app.search_bar.read(cx).line.clone();
        line.update(cx, |input, cx| input.set_value("b", window, cx));
        app.refresh_filters(cx);
        window.focus(&app.views[app.active].panel.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let searching = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| (app.search.is_some(), app.flat));
    let editing = |cx: &mut VisualTestContext| app.read_with(cx, |app, cx| app.views[app.active].table.read(cx).delegate().is_editing());
    assert_eq!(searching(cx), (true, true), "searched, flat");

    cx.simulate_keystrokes("ctrl-shift-n");
    assert_eq!(searching(cx), (false, false), "put aside");
    until(&app, cx, &["Ordner", "a.txt"], "named in the folder", |cx| editing(cx));
    cx.simulate_keystrokes("escape");
    until(&app, cx, &["Ordner", "a.txt"], "taken away", |cx| shown(&app, cx, false) == ["Ordner", "a.txt"]);
    assert!(!root.join(crate::model::NewKind::Folder.default_name()).exists());
    cx.simulate_keystrokes("escape");
    assert_eq!(searching(cx), (true, true), "the search back");
    let _ = std::fs::remove_dir_all(&root);
}

/// Leaving the name field for something else – the address bar here –
/// keeps the name typed, and the focus stays where it went.
#[gpui_kit::test]
fn leaving_the_name_field_keeps_the_focus_elsewhere(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "new-leave", &[], &["a.txt"]);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| window.focus(&app.views[app.active].panel.focus_handle(cx), cx));
    let editing = |cx: &mut VisualTestContext| app.read_with(cx, |app, cx| app.views[app.active].table.read(cx).delegate().is_editing());
    cx.simulate_keystrokes("ctrl-shift-n");
    until(&app, cx, &["a.txt"], "its name edited in place", |cx| editing(cx));
    cx.simulate_input("Fotos");
    // The address bar takes the focus; the field hears of it on the next
    // frame – which a window never shown does not draw: told by hand.
    app.update_in(cx, |app, window, cx| window.focus(&app.address.focus_handle(cx), cx));
    let field = app.read_with(cx, |app, cx| {
        let list = app.views[app.active].table.read(cx).delegate();
        list.selection().first().and_then(|&node| list.editing_input(node)).expect("the name field")
    });
    field.update(cx, |_, cx| cx.emit(gpui_kit::component::input::InputEvent::Blur));
    until(&app, cx, &["a.txt"], "named", |cx| shown(&app, cx, false) == ["Fotos", "a.txt"]);
    let focused = app.update_in(cx, |app, window, cx| app.address.focus_handle(cx).is_focused(window));
    assert!(focused, "the address bar keeps the focus");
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
    let done = platzwart_archive::Extracted { files: 2, bytes: 4, created: vec![root.join("neu.txt"), root.join("Da/x.txt")], skipped: Vec::new(), ..Default::default() };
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

/// What went and what came are taken as told – the thread that did the
/// change looked on disk ([`OwnChange::on_disk`]): the window does not.
#[gpui_kit::test]
fn what_went_is_taken_as_told(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-told", &[], &["a.txt", "b.txt"]);
    let cx = &mut cx;
    // Still on disk – told it went, it leaves the tree all the same.
    app.update(cx, |app, cx| app.show_change(OwnChange { gone: vec![root.join("a.txt")], ..Default::default() }, cx));
    assert!(!known(&app, cx, &root.join("a.txt")), "taken as told, not looked at");
    assert!(known(&app, cx, &root.join("b.txt")));
    let _ = std::fs::remove_dir_all(&root);
}

/// Many gone at once – a folder and what was in it among them: looked up
/// in one go, each taken out of the tree once, the size above them down
/// by what went (not twice by what was in the folder).
#[gpui_kit::test]
fn many_gone_at_once(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-gone-many", &["Unter"], &["a.txt", "b.txt", "Unter/c.txt"]);
    let cx = &mut cx;
    let size = |app: &Entity<Platzwart>, cx: &mut VisualTestContext, path: &Path| {
        app.read_with(cx, |app, _| {
            let tree = app.tree.clone().unwrap();
            let whole = tree.whole();
            whole.find_path(path).map(|n| whole.node(n).size)
        })
    };
    let before = size(&app, cx, &root).unwrap();
    let went = size(&app, cx, &root.join("a.txt")).unwrap() + size(&app, cx, &root.join("Unter")).unwrap();
    std::fs::remove_dir_all(root.join("Unter")).unwrap();
    std::fs::remove_file(root.join("a.txt")).unwrap();
    let gone = vec![root.join("Unter"), root.join("Unter/c.txt"), root.join("a.txt")];
    app.update(cx, |app, cx| app.show_change(OwnChange { gone, ..Default::default() }, cx));
    assert!(!known(&app, cx, &root.join("Unter")) && !known(&app, cx, &root.join("a.txt")), "gone at once");
    assert!(known(&app, cx, &root.join("b.txt")));
    assert_eq!(size(&app, cx, &root), Some(before - went));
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
    assert!(!root.join("b.txt").exists(), "undone on a thread: not yet");
    cx.run_until_parked();
    assert!(root.join("b.txt").is_file());
    let message = app.read_with(cx, |app, _| app.message.as_ref().map(|m| m.to_string())).unwrap_or_default();
    assert!(message.contains("a.txt"), "{message}");
    let left = app.update(cx, |app, _| app.history.pop());
    let Some((label, crate::undo::Entry::Moved(left))) = left else { panic!("the undo is gone") };
    assert_eq!((label.as_str(), left.moved), ("Move", vec![(root.join("a.txt"), root.join("Unter/a.txt"))]));
    let _ = std::fs::remove_dir_all(&root);
}

/// Dropped on a folder of the same drive with nothing held down: moved
/// there, not copied – which drive it is, asked on a thread – and the move
/// can be undone.
#[gpui_kit::test]
fn a_drop_on_the_same_drive_moves(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "change-drop", &["Unter"], &["a.txt", "b.txt"]);
    let cx = &mut cx;
    let unter = app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(&root.join("Unter")).unwrap());
    let dropped = vec![root.join("a.txt")];
    app.update_in(cx, |app, window, cx| app.dropped(crate::model::DropTarget::Folder(unter), dropped, window, cx));

    until(&app, cx, &["Unter", "b.txt"], "moved, not copied", |_| root.join("Unter/a.txt").is_file() && !root.join("a.txt").exists());
    until(&app, cx, &["Unter", "b.txt"], "the folder dropped on is selected", |cx| shown(&app, cx, true) == ["Unter"]);
    let undo = app.update(cx, |app, _| app.history.pop());
    assert!(matches!(undo, Some((_, crate::undo::Entry::Moved(_)))), "a move to undo");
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
