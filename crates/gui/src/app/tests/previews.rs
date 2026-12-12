//! More than one preview (see `crate::app::previews`): opening another,
//! the files going to the one used last, pins, the layout.

use std::path::PathBuf;

use super::app_in_window;
use crate::app::{Origin, PanelKind, Platzwart};
use crate::layout::Layout;
use crate::preview_panel::{PreviewEvent, PreviewPanel};
use gpui_kit::component::dock::PanelId;
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext};
use platzwart_core::NodeId;

/// A folder of its own with three text files, scanned: the tree, the
/// folder, the files.
fn scanned(name: &str) -> (platzwart_core::FsTree, NodeId, [NodeId; 3]) {
    let root = std::env::temp_dir().join(format!("platzwart-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("texte")).unwrap();
    for file in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(root.join("texte").join(file), file).unwrap();
    }
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let at = |path: &str| tree.find_path(&root.join(path)).unwrap();
    let (folder, files) = (at("texte"), [at("texte/a.txt"), at("texte/b.txt"), at("texte/c.txt")]);
    (tree, folder, files)
}

/// The app on its own folder, "texte" shown, the Preview panel open.
fn app_with_preview(cx: &mut TestAppContext, name: &str) -> (Entity<Platzwart>, VisualTestContext, [NodeId; 3]) {
    cx.update(gpui_kit::init);
    let (tree, texte, files) = scanned(name);
    let (app, mut cx) = app_in_window(cx, tree);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_folder(texte, Origin::Other, window, cx);
        app.set_panel_open(PanelKind::Preview, true, window, cx);
    });
    cx.run_until_parked();
    (app, cx, files)
}

/// Selects `node` in the list.
fn select(app: &Entity<Platzwart>, node: NodeId, cx: &mut VisualTestContext) {
    app.update(cx, |app, cx| app.select_in_list(node, cx));
    cx.run_until_parked();
}

/// The file names the previews show, the first first.
fn shown(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> Vec<Option<String>> {
    app.read_with(cx, |app, cx| {
        app.previews()
            .map(|p| p.read(cx).shown().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()))
            .collect()
    })
}

fn names(names: &[&str]) -> Vec<Option<String>> {
    names.iter().map(|n| (!n.is_empty()).then(|| n.to_string())).collect()
}

/// Clicks the button `id` of the preview in front (its tab row).
fn click(cx: &mut VisualTestContext, id: &'static str) {
    let at = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} drawn")).center();
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
}

fn preview(app: &Entity<Platzwart>, ix: usize, cx: &mut VisualTestContext) -> Entity<PreviewPanel> {
    app.read_with(cx, |app, _| app.previews().nth(ix).cloned().expect("the preview"))
}

/// The "+" in the preview's tab row opens a second preview, in the dock
/// beside the first; the files selected go to it from then on. Brought to
/// the front (its tab) or clicked, a preview takes them again – the file
/// selected then at once – and the other keeps what it showed.
#[gpui_kit::test]
fn a_second_preview_takes_the_files(cx: &mut TestAppContext) {
    let (app, mut cx, [a, b, c]) = app_with_preview(cx, "previews-second");
    let cx = &mut cx;
    select(&app, a, cx);
    assert_eq!(shown(&app, cx), names(&["a.txt"]));

    click(cx, "another-preview");
    let second = preview(&app, 1, cx);
    let in_dock = app.read_with(cx, |app, cx| app.dock.read(cx).panel(PanelId::from(second.entity_id())).is_some());
    assert!(in_dock, "the second preview is in the dock");
    assert_eq!(shown(&app, cx), names(&["a.txt", "a.txt"]), "it shows the file selected at once");
    // Its buttons are right of the tabs, not left of them.
    let tabs = cx.debug_bounds("tab-row-tabs").expect("the previews' tabs drawn");
    let buttons = cx.debug_bounds("another-preview").expect("the + drawn");
    assert!(buttons.left() >= tabs.right(), "the buttons right of the tabs: {buttons:?}, tabs {tabs:?}");

    select(&app, b, cx);
    assert_eq!(shown(&app, cx), names(&["a.txt", "b.txt"]), "the second, opened last, takes the files");

    // The first's tab to the front: the files go there.
    let first = preview(&app, 0, cx);
    app.update_in(cx, |app, window, cx| {
        app.dock.update(cx, |area, cx| area.select_panel(PanelId::from(first.entity_id()), window, cx));
    });
    cx.run_until_parked();
    select(&app, c, cx);
    assert_eq!(shown(&app, cx), names(&["c.txt", "b.txt"]), "the first, brought to the front, takes them");

    // The second's tab to the front and clicked into: it takes the file
    // selected now, and the next.
    app.update_in(cx, |app, window, cx| {
        app.dock.update(cx, |area, cx| area.select_panel(PanelId::from(second.entity_id()), window, cx));
    });
    cx.run_until_parked();
    // (Brought to the front, it took "c" already; back to the first by hand.)
    first.update(cx, |_, cx| cx.emit(PreviewEvent::Activated));
    cx.run_until_parked();
    select(&app, a, cx);
    assert_eq!(shown(&app, cx), names(&["a.txt", "c.txt"]));
    let inside = cx.debug_bounds("preview-panel").expect("the preview in front drawn").center();
    cx.simulate_click(inside, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(shown(&app, cx), names(&["a.txt", "a.txt"]), "clicked, it shows the file selected");
    select(&app, b, cx);
    assert_eq!(shown(&app, cx), names(&["a.txt", "b.txt"]), "and the next");
}

/// A pinned preview keeps its file: the files go to the unpinned one used
/// last. With all pinned, none changes; unpinned, a preview follows again.
#[gpui_kit::test]
fn a_pinned_preview_keeps_its_file(cx: &mut TestAppContext) {
    let (app, mut cx, [a, b, c]) = app_with_preview(cx, "previews-pinned");
    let cx = &mut cx;
    select(&app, a, cx);
    click(cx, "another-preview");
    select(&app, b, cx);
    assert_eq!(shown(&app, cx), names(&["a.txt", "b.txt"]));

    // The second (in front) pinned with its own button: the files go to the first.
    click(cx, "pin-preview");
    assert!(preview(&app, 1, cx).read_with(cx, |p, _| p.pinned));
    select(&app, c, cx);
    assert_eq!(shown(&app, cx), names(&["c.txt", "b.txt"]), "the pinned one keeps its file");

    // Both pinned: nothing goes anywhere.
    let first = preview(&app, 0, cx);
    first.update(cx, |p, cx| {
        p.pinned = true;
        cx.emit(PreviewEvent::Activated);
    });
    cx.run_until_parked();
    select(&app, a, cx);
    assert_eq!(shown(&app, cx), names(&["c.txt", "b.txt"]), "all pinned: none changes");
    assert!(app.read_with(cx, |app, cx| app.preview_target(cx).is_none()));

    // The second unpinned: it follows again, the file selected now first.
    click(cx, "pin-preview");
    assert_eq!(shown(&app, cx), names(&["c.txt", "a.txt"]), "unpinned, it takes the file selected");
    select(&app, b, cx);
    assert_eq!(shown(&app, cx), names(&["c.txt", "b.txt"]));
}

/// The previews and their pins, with the files the pinned keep, come
/// back with the layout.
#[gpui_kit::test]
fn the_previews_come_back_with_the_layout(cx: &mut TestAppContext) {
    let (app, mut cx, [a, b, _]) = app_with_preview(cx, "previews-layout");
    let cx = &mut cx;
    select(&app, a, cx);
    click(cx, "another-preview");
    click(cx, "another-preview");
    select(&app, b, cx);
    // The third keeps "b", the first is pinned on "a".
    click(cx, "pin-preview");
    preview(&app, 0, cx).update(cx, |p, _| p.pinned = true);
    let text = app.read_with(cx, |app, cx| app.current_layout(cx).to_text());
    let path = |app: &Entity<Platzwart>, ix: usize, cx: &mut VisualTestContext| -> (bool, Option<PathBuf>) {
        preview(app, ix, cx).read_with(cx, |p, _| (p.pinned, p.shown().map(|f| f.to_path_buf())))
    };
    let before: Vec<_> = (0..3).map(|ix| path(&app, ix, cx)).collect();

    let (tree, _, _) = scanned("previews-layout-2");
    let (again, mut cx2) = app_in_window(cx, tree);
    let cx2 = &mut cx2;
    again.update_in(cx2, |app, window, cx| app.apply_layout(Layout::parse(&text), window, cx));
    cx2.run_until_parked();
    assert!(again.read_with(cx2, |app, cx| app.panel_open(PanelKind::Preview, cx)));
    assert_eq!(again.read_with(cx2, |app, _| app.more_previews.len()), 2, "both others come back");
    let after: Vec<_> = (0..3).map(|ix| path(&again, ix, cx2)).collect();
    assert!(after[0].0 && after[2].0 && !after[1].0, "the pins come back: {after:?}");
    assert_eq!(after[0].1, before[0].1, "the first keeps its file");
    assert_eq!(after[2].1, before[2].1, "the third keeps its file");
    assert!(after[0].1.as_ref().is_some_and(|f| f.ends_with("a.txt")));
    assert!(after[2].1.as_ref().is_some_and(|f| f.ends_with("b.txt")));
}

/// A preview with text edited and not saved asks before it closes – and
/// before the window does: Cancel keeps it; Discard closes it, the file as
/// it was.
#[gpui_kit::test]
fn unsaved_text_asks_before_closing(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt as _;
    let (app, mut cx, [a, _, _]) = app_with_preview(cx, "previews-unsaved");
    let cx = &mut cx;
    select(&app, a, cx);
    click(cx, "another-preview");
    let second = preview(&app, 1, cx);
    // A file of its own (the scanned ones are gone).
    let dir = std::env::temp_dir().join(format!("platzwart-previews-unsaved-file-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("notiz.txt");
    std::fs::write(&file, "Text\n").unwrap();
    second.update(cx, |p, cx| {
        p.pinned = true;
        p.show(Some(file.clone()), false, cx);
    });
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    second.update_in(cx, |p, window, cx| p.focus_editor(window, cx));
    cx.simulate_keystrokes("n e u");
    cx.run_until_parked();
    assert!(second.read_with(cx, |p, _| p.is_dirty()), "edited");
    let dialog = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, cx| window.has_active_dialog(cx))
    };

    let id = second.entity_id();
    app.update_in(cx, |app, window, cx| app.close_preview(id, window, cx));
    assert!(dialog(cx), "asked");
    cx.simulate_keystrokes("escape");
    assert!(!dialog(cx));
    assert_eq!(app.read_with(cx, |app, _| app.more_previews.len()), 1, "cancelled: still open");

    assert!(!app.update_in(cx, |app, window, cx| app.all_saved(window, cx)), "the window stays");
    assert!(dialog(cx), "asked for the window too");
    cx.simulate_keystrokes("escape");
    assert!(!dialog(cx));

    app.update_in(cx, |app, window, cx| app.close_preview(id, window, cx));
    assert!(dialog(cx));
    // Cancel, Discard, Save (the main one).
    cx.simulate_keystrokes("left enter");
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(app.read_with(cx, |app, _| app.more_previews.len()), 0, "given up: closed");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "Text\n");
    assert!(app.update_in(cx, |app, window, cx| app.all_saved(window, cx)), "nothing left to ask for");
    std::fs::remove_dir_all(&dir).ok();
}

/// A file chosen in the Changes panel goes into the preview and the
/// details – also when the list's details are brought up to date again
/// (the tree changing, a tick) – until the list's selection changes: then
/// the list's file again.
#[gpui_kit::test]
fn a_file_chosen_among_the_changes_is_previewed(cx: &mut TestAppContext) {
    use crate::changes_panel::ChangesEvent;
    let (app, mut cx, [a, b, c]) = app_with_preview(cx, "previews-changes");
    let cx = &mut cx;
    select(&app, a, cx);
    assert_eq!(shown(&app, cx), names(&["a.txt"]));
    let details = |cx: &mut VisualTestContext| app.read_with(cx, |app, cx| app.details.read(cx).nodes().to_vec());
    let path = app.read_with(cx, |app, _| app.tree.as_ref().unwrap().borrow().path(b));
    app.update(cx, |app, cx| app.changes.update(cx, |_, cx| cx.emit(ChangesEvent::Chosen(path.clone()))));
    cx.run_until_parked();
    assert_eq!(shown(&app, cx), names(&["b.txt"]), "the file chosen among the changes");
    assert_eq!(details(cx), [b]);

    app.update(cx, |app, cx| app.update_details(cx));
    cx.run_until_parked();
    assert_eq!(shown(&app, cx), names(&["b.txt"]), "brought up to date: still the one chosen");
    assert_eq!(details(cx), [b]);

    select(&app, c, cx);
    assert_eq!(shown(&app, cx), names(&["c.txt"]), "chosen in the list: the list's file");
    assert_eq!(details(cx), [c]);
}
