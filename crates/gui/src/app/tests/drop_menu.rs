//! Dragging with the right mouse button (see `crate::right_drag`): let go
//! on a folder, a menu asks what to do there (see `crate::app::drop_menu`),
//! and what is chosen is done. The whole app in a window never shown, each
//! test on a folder of its own under %TEMP%; the programs' entries for a
//! drop are made up – nothing of the system's is read or run.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use super::app_in_window;
use super::own_change::{tick, until};
use crate::app::{Origin, Platzwart};
use gpui_kit::test::TestQueryExt as _;
use gpui_kit::{Entity, ExternalPaths, FileDropEvent, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px, size};

/// A fresh folder under %TEMP% with `dirs`, `files` (each holding its own
/// name) and the ZIP archives `zips` ("fotos.zip" holds "fotos.txt"),
/// scanned, the app on it, the list showing it.
fn app_on(cx: &mut TestAppContext, name: &str, dirs: &[&str], files: &[&str], zips: &[&str]) -> (Entity<Platzwart>, VisualTestContext, PathBuf) {
    app_on_made(cx, name, |root| {
        for dir in dirs {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in files {
            std::fs::write(root.join(file), file).unwrap();
        }
        for zip in zips {
            let stem = Path::new(zip).file_stem().unwrap().to_string_lossy().into_owned();
            zip_of(&root.join(zip), &[(&format!("{stem}.txt"), &stem)]);
        }
    })
}

/// A fresh folder under %TEMP%, filled by `make`, scanned, the app on it,
/// the list showing it.
pub(super) fn app_on_made(cx: &mut TestAppContext, name: &str, make: impl FnOnce(&Path)) -> (Entity<Platzwart>, VisualTestContext, PathBuf) {
    cx.update(gpui_kit::init);
    // The scan, the watcher and the work chosen run on threads of their own.
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("platzwart-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    make(&root);
    let tree = platzwart_core::scan(&root).unwrap();
    let top = tree.find_path(&root).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    cx.simulate_resize(size(px(1200.), px(800.)));
    app.update_in(&mut cx, |app, window, cx| app.open_folder(top, Origin::Other, window, cx));
    tick(&mut cx);
    (app, cx, root)
}

/// A ZIP archive at `path` of `files` (name, content).
pub(super) fn zip_of(path: &Path, files: &[(&str, &str)]) {
    let source = path.with_extension("source");
    std::fs::create_dir_all(&source).unwrap();
    for (name, content) in files {
        std::fs::write(source.join(name), content).unwrap();
    }
    let spec = platzwart_archive::ArchiveSpec {
        output: path.to_path_buf(),
        format: platzwart_archive::Format::Zip,
        level: 0,
        base: source.clone(),
        entries: files.iter().map(|(name, _)| source.join(name)).collect(),
    };
    platzwart_archive::create(&spec, None, &platzwart_archive::Progress::new()).unwrap();
    std::fs::remove_dir_all(&source).unwrap();
}

/// Draws the window anew (what opened meanwhile).
pub(super) fn drawn(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Where the name of `name` is drawn in the list: its middle.
fn name_at(app: &Entity<Platzwart>, cx: &mut VisualTestContext, name: &str) -> Point<Pixels> {
    drawn(cx);
    let row = app.read_with(cx, |app, cx| {
        let tree = app.tree.clone().unwrap();
        let tree = tree.borrow();
        app.views[app.active].table.read(cx).delegate().entries().iter().position(|&n| tree.name(n) == name)
    });
    let row = row.unwrap_or_else(|| panic!("{name} in the list"));
    cx.debug_bounds(format!("name-{row}").leak()).unwrap_or_else(|| panic!("{name} drawn")).center()
}

/// Selects `names` (in `folder`, the one shown) in the list.
fn select(app: &Entity<Platzwart>, cx: &mut VisualTestContext, folder: &Path, names: &[&str]) {
    app.update(cx, |app, cx| {
        let tree = app.tree.clone().unwrap();
        let nodes: Vec<_> = names.iter().map(|name| tree.whole().find_path(&folder.join(name)).unwrap()).collect();
        app.views[app.active].table.update(cx, |table, cx| {
            table.delegate_mut().select_shown(&nodes);
            cx.notify();
        });
    });
    drawn(cx);
}

/// Drags with the right mouse button from `from` to `to`, a few steps on
/// the way, and lets go there.
fn right_drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    cx.simulate_mouse_down(from, MouseButton::Right, Modifiers::none());
    for step in 1..=3 {
        cx.simulate_mouse_move(from + point(px(0.), px(4. * step as f32)), Some(MouseButton::Right), Modifiers::none());
        cx.run_until_parked();
    }
    cx.simulate_mouse_move(to, Some(MouseButton::Right), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Right, Modifiers::none());
    drawn(cx);
}

fn menu_open(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> bool {
    app.read_with(cx, |app, _| app.drop_menu.is_some())
}

/// The menu's entry `key` (copy, move, link, extract-here, extract-each,
/// cancel), if drawn.
fn entry(cx: &mut VisualTestContext, key: &str) -> Option<gpui_kit::Bounds<Pixels>> {
    cx.debug_bounds(format!("drop-menu-{key}").leak())
}

/// Chooses the menu's entry `key`.
fn choose(cx: &mut VisualTestContext, key: &str) {
    let bounds = entry(cx, key).unwrap_or_else(|| panic!("the entry {key} drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    drawn(cx);
}

fn labelled(cx: &mut VisualTestContext, label: &str) -> bool {
    cx.update(|window, _| window.try_find_by_label(label).is_some())
}

/// Dragged with the right button onto a folder and let go: a menu asks,
/// nothing happened yet. "Move here" moves it there (a step to undo),
/// "Copy here" copies; no archive, no entries to extract.
#[gpui_kit::test]
fn a_right_drag_asks_then_moves_or_copies(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-move", &["Ziel"], &["a.txt", "b.txt"], &[]);
    let cx = &mut cx;
    let (from, to) = (name_at(&app, cx, "a.txt"), name_at(&app, cx, "Ziel"));
    right_drag(cx, from, to);
    assert!(menu_open(&app, cx), "the menu asks");
    for key in ["copy", "move", "link", "cancel"] {
        assert!(entry(cx, key).is_some(), "{key} offered");
    }
    assert!(entry(cx, "extract-here").is_none() && entry(cx, "extract-each").is_none(), "nothing to extract");
    assert!(root.join("a.txt").is_file() && !root.join("Ziel/a.txt").exists(), "nothing done yet");

    choose(cx, "move");
    assert!(!menu_open(&app, cx), "closed once chosen");
    until(&app, cx, &["Ziel", "b.txt"], "moved", |_| root.join("Ziel/a.txt").is_file() && !root.join("a.txt").exists());
    let undo = app.update(cx, |app, _| app.history.pop());
    assert!(matches!(undo, Some((_, crate::undo::Entry::Moved(_)))), "a move to undo");

    let (from, to) = (name_at(&app, cx, "b.txt"), name_at(&app, cx, "Ziel"));
    right_drag(cx, from, to);
    choose(cx, "copy");
    until(&app, cx, &["Ziel", "b.txt"], "copied", |_| root.join("Ziel/b.txt").is_file());
    assert!(root.join("b.txt").is_file(), "the copy's source stays");
    let _ = std::fs::remove_dir_all(&root);
}

/// Pressed with the right button and let go without moving: the context
/// menu opens – as the button goes up, not before – and no drop menu.
#[gpui_kit::test]
fn a_right_click_still_opens_the_context_menu(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-click", &["Ziel"], &["a.txt"], &[]);
    let cx = &mut cx;
    let open: &'static str = format!("menu-entry-{}", crate::menu_custom::Own::Open.label()).leak();
    let at = name_at(&app, cx, "a.txt");
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    drawn(cx);
    assert!(cx.debug_bounds(open).is_none(), "held back while the button is down");
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    drawn(cx);
    assert!(cx.debug_bounds(open).is_some(), "the context menu opened");
    assert!(!menu_open(&app, cx));
    let _ = std::fs::remove_dir_all(&root);
}

/// "Cancel" and Esc close the menu and leave everything as it was.
#[gpui_kit::test]
fn cancel_or_escape_do_nothing(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-cancel", &["Ziel"], &["a.txt"], &[]);
    let cx = &mut cx;
    let (from, to) = (name_at(&app, cx, "a.txt"), name_at(&app, cx, "Ziel"));
    right_drag(cx, from, to);
    choose(cx, "cancel");
    assert!(!menu_open(&app, cx), "closed");

    right_drag(cx, from, to);
    assert!(menu_open(&app, cx));
    cx.simulate_keystrokes("escape");
    drawn(cx);
    assert!(!menu_open(&app, cx), "closed by Esc");
    tick(cx);
    assert!(root.join("a.txt").is_file());
    assert_eq!(std::fs::read_dir(root.join("Ziel")).unwrap().count(), 0, "nothing landed");
    assert!(app.update(cx, |app, _| app.history.pop()).is_none(), "nothing to undo");
    let _ = std::fs::remove_dir_all(&root);
}

/// "Create shortcut here" (a link on Linux and macOS): one to the file in
/// the folder, the file stays; a step to undo.
#[gpui_kit::test]
fn a_link_to_what_was_dropped(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-link", &["Ziel"], &["a.txt"], &[]);
    let cx = &mut cx;
    let (from, to) = (name_at(&app, cx, "a.txt"), name_at(&app, cx, "Ziel"));
    right_drag(cx, from, to);
    choose(cx, "link");
    let made = |_: &mut VisualTestContext| std::fs::read_dir(root.join("Ziel")).unwrap().count() == 1;
    until(&app, cx, &["Ziel", "a.txt"], "the link made", made);
    let link = std::fs::read_dir(root.join("Ziel")).unwrap().next().unwrap().unwrap().path();
    if cfg!(windows) {
        assert_eq!(link.extension().and_then(|e| e.to_str()), Some("lnk"), "a shortcut: {link:?}");
    } else {
        assert_eq!(std::fs::read_link(&link).unwrap(), root.join("a.txt"));
    }
    assert!(root.join("a.txt").is_file(), "the file stays");
    let undo = app.update(cx, |app, _| app.history.pop());
    assert!(matches!(&undo, Some((_, crate::undo::Entry::Created(made))) if *made == [link.clone()]), "the link to undo");
    let _ = std::fs::remove_dir_all(&root);
}

/// One archive: "Extract here" puts what is in it right into the folder;
/// "Extract to “fotos/”" into a new folder named after it there. The
/// archive stays.
#[gpui_kit::test]
fn one_archive_extracts_here_or_into_its_own_folder(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-zip", &["Hier", "Eigen"], &[], &["fotos.zip"]);
    let cx = &mut cx;
    let stay = ["Eigen", "Hier", "fotos.zip"];
    let (from, to) = (name_at(&app, cx, "fotos.zip"), name_at(&app, cx, "Hier"));
    right_drag(cx, from, to);
    let into = tr!("Extract to “{name}”", name = format!("fotos{MAIN_SEPARATOR}"));
    assert!(labelled(cx, &into), "{into} offered");
    choose(cx, "extract-here");
    until(&app, cx, &stay, "extracted here", |_| root.join("Hier/fotos.txt").is_file());
    assert!(!root.join("Hier/fotos").exists(), "not into a folder of its own");

    let (from, to) = (name_at(&app, cx, "fotos.zip"), name_at(&app, cx, "Eigen"));
    right_drag(cx, from, to);
    choose(cx, "extract-each");
    until(&app, cx, &stay, "extracted into its own folder", |_| root.join("Eigen/fotos/fotos.txt").is_file());
    assert!(root.join("fotos.zip").is_file(), "the archive stays");
    let _ = std::fs::remove_dir_all(&root);
}

/// Several archives (and a file besides): "Extract here" puts what is in
/// each right into the folder, "Extract to “*/”" each into a folder of its
/// own; the file is no archive and is left out.
#[gpui_kit::test]
fn several_archives_extract_here_or_each_into_its_own(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-zips", &["Hier", "Eigen"], &["notiz.txt"], &["fotos.zip", "musik.zip"]);
    let cx = &mut cx;
    let stay = ["Eigen", "Hier", "fotos.zip", "musik.zip", "notiz.txt"];
    select(&app, cx, &root, &["fotos.zip", "musik.zip", "notiz.txt"]);
    let (from, to) = (name_at(&app, cx, "musik.zip"), name_at(&app, cx, "Hier"));
    right_drag(cx, from, to);
    let each = tr!("Extract to “{name}”", name = format!("*{MAIN_SEPARATOR}"));
    assert!(labelled(cx, &each), "{each} offered");
    choose(cx, "extract-here");
    until(&app, cx, &stay, "both extracted here", |_| root.join("Hier/fotos.txt").is_file() && root.join("Hier/musik.txt").is_file());
    assert!(!root.join("Hier/notiz.txt").exists(), "no archive, not taken along");

    select(&app, cx, &root, &["fotos.zip", "musik.zip", "notiz.txt"]);
    let (from, to) = (name_at(&app, cx, "fotos.zip"), name_at(&app, cx, "Eigen"));
    right_drag(cx, from, to);
    choose(cx, "extract-each");
    let both = |_: &mut VisualTestContext| root.join("Eigen/fotos/fotos.txt").is_file() && root.join("Eigen/musik/musik.txt").is_file();
    until(&app, cx, &stay, "each into its own folder", both);
    assert_eq!(std::fs::read_dir(root.join("Eigen")).unwrap().count(), 2, "nothing else there");
    let _ = std::fs::remove_dir_all(&root);
}

/// Files from outside (Explorer, the desktop) dragged in with the right
/// button: the same menu asks. With the left button: no menu, done at
/// once (on the same drive: moved).
#[gpui_kit::test]
fn files_from_outside_dragged_with_the_right_button_ask(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-outside", &["Ziel"], &["a.txt"], &[]);
    let cx = &mut cx;
    let outside = root.with_extension("outside");
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("draussen.txt"), "x").unwrap();
    std::fs::write(outside.join("links.txt"), "x").unwrap();
    let to = name_at(&app, cx, "Ziel");
    let drop_in = |cx: &mut VisualTestContext, name: &str| {
        let paths = ExternalPaths(vec![outside.join(name)].into());
        cx.simulate_event(FileDropEvent::Entered { position: to - point(px(0.), px(8.)), paths });
        cx.simulate_event(FileDropEvent::Pending { position: to });
        cx.simulate_event(FileDropEvent::Submit { position: to });
        drawn(cx);
    };

    crate::right_drag::pretend_right_held(true);
    drop_in(cx, "draussen.txt");
    assert!(menu_open(&app, cx), "the menu asks");
    choose(cx, "copy");
    until(&app, cx, &["Ziel", "a.txt"], "copied", |_| root.join("Ziel/draussen.txt").is_file());
    assert!(outside.join("draussen.txt").is_file(), "the copy's source stays");

    crate::right_drag::pretend_right_held(false);
    drop_in(cx, "links.txt");
    assert!(!menu_open(&app, cx), "no menu");
    until(&app, cx, &["Ziel", "a.txt"], "moved at once", |_| root.join("Ziel/links.txt").is_file() && !outside.join("links.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

/// On Windows the menu also has what programs add for such a drop (here
/// one made up): chosen, it runs for what was dropped and where – and
/// Platzwart itself does nothing.
#[cfg(windows)]
#[gpui_kit::test]
fn the_programs_entries_run_for_the_drop(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-programs", &["Ziel"], &["a.txt"], &[]);
    let cx = &mut cx;
    let made_up = platzwart_shell::MenuEntry::Item { id: 9, label: "Mit Probe hierher".into(), icon: None, enabled: true };
    let (file, dest) = (root.join("a.txt"), root.join("Ziel"));
    cx.update(|_, cx| crate::explorer_menu::pretend_drop_read(vec![file.clone()], dest.clone(), Some(vec![made_up]), cx));
    let (from, to) = (name_at(&app, cx, "a.txt"), name_at(&app, cx, "Ziel"));
    right_drag(cx, from, to);
    assert!(!labelled(cx, tr!("Explorer menu is still loading …")), "read already");
    let program = cx.debug_bounds("menu-entry-Mit Probe hierher").expect("the program's entry");
    assert!(crate::explorer_menu::drops_run().is_empty());
    cx.simulate_click(program.center(), Modifiers::none());
    drawn(cx);
    assert_eq!(crate::explorer_menu::drops_run(), [(vec![file.clone()], dest.clone(), 9)]);
    assert!(!menu_open(&app, cx), "closed once chosen");
    tick(cx);
    assert!(file.is_file() && std::fs::read_dir(&dest).unwrap().count() == 0, "Platzwart did nothing itself");
    let _ = std::fs::remove_dir_all(&root);
}

/// A folder of the folder tree dragged with the right button onto one in
/// the list: the menu asks – and the tree did not open the folder pressed
/// on; "Move here" moves it.
#[gpui_kit::test]
fn a_folder_from_the_tree_dragged_with_the_right_button(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-tree", &["Quelle", "Ziel"], &["Quelle/q.txt"], &[]);
    let cx = &mut cx;
    let (quelle, shown) = app.read_with(cx, |app, _| (app.tree.clone().unwrap().whole().find_path(&root.join("Quelle")).unwrap(), app.current));
    // Unfolded, so that it is drawn – the folder shown stays the one
    // selected there (one pressed on that is selected opens nothing).
    app.update(cx, |app, cx| {
        app.folders.update(cx, |folders, cx| {
            folders.reveal(quelle, cx);
            folders.reveal(shown, cx);
        })
    });
    tick(cx);
    let row = app.read_with(cx, |app, cx| app.folders.read(cx).row_of(quelle)).expect("Quelle in the tree");
    drawn(cx);
    let from = cx.debug_bounds(format!("folder-row-{row}").leak()).expect("its row drawn").center();
    let to = name_at(&app, cx, "Ziel");
    right_drag(cx, from, to);
    assert!(menu_open(&app, cx), "the menu asks");
    assert_eq!(app.read_with(cx, |app, _| app.current), shown, "the tree opened nothing");
    choose(cx, "move");
    until(&app, cx, &["Ziel"], "moved", |_| root.join("Ziel/Quelle/q.txt").is_file() && !root.join("Quelle").exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// On Windows a drag with the right button past the window's edge goes on
/// to Windows' own (here only noted down), as with the left one: where it
/// is dropped, Explorer asks.
#[cfg(windows)]
#[gpui_kit::test]
fn a_right_drag_past_the_edge_leaves_the_window(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on(cx, "rdrag-out", &[], &["a.txt"], &[]);
    let cx = &mut cx;
    let from = name_at(&app, cx, "a.txt");
    cx.simulate_mouse_down(from, MouseButton::Right, Modifiers::none());
    for step in 1..=3 {
        cx.simulate_mouse_move(from + point(px(0.), px(4. * step as f32)), Some(MouseButton::Right), Modifiers::none());
        cx.run_until_parked();
    }
    assert!(cx.update(|_, cx| cx.has_active_drag()), "dragged inside the window");
    cx.simulate_mouse_move(point(px(-20.), from.y), Some(MouseButton::Right), Modifiers::none());
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.has_active_drag()), "gpui's drag ended");
    assert_eq!(crate::app::DRAGGED_OUT.with_borrow(|d| d.clone()), [vec![root.join("a.txt")]]);
    cx.simulate_mouse_up(point(px(-20.), from.y), MouseButton::Right, Modifiers::none());
    drawn(cx);
    assert!(!menu_open(&app, cx), "no menu of its own");
    let _ = std::fs::remove_dir_all(&root);
}
