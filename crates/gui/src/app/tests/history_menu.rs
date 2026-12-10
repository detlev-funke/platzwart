//! The menus of Back and Forward (see `crate::app::history_menu`).

use std::time::Duration;

use super::app_in_window;
use crate::app::Origin;
use crate::app::history_menu::{HOLD, options_line};
use crate::file_list::ListMode;
use crate::search_chips::{self, Chip};
use gpui_kit::{Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use platzwart_core::NodeId;

/// A folder of its own with `files`, scanned; the folders asked for.
fn scanned(name: &str, files: &[&str], folders: [&str; 3]) -> (platzwart_core::FsTree, [NodeId; 3]) {
    let root = std::env::temp_dir().join(format!("platzwart-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for file in files {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let nodes = folders.map(|f| tree.find_path(&root.join(f)).unwrap());
    (tree, nodes)
}

/// Where the button `id` ("back", "forward") was drawn: its middle.
fn button(cx: &mut VisualTestContext, id: &'static str) -> gpui_kit::Point<gpui_kit::Pixels> {
    cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} drawn")).center()
}

/// Which menu is open: `Some(true)` Forward's, `Some(false)` Back's.
fn menu_open(app: &gpui_kit::Entity<crate::app::Platzwart>, cx: &mut VisualTestContext) -> Option<bool> {
    app.read_with(cx, |app, _| app.history_menu.as_ref().map(|open| open.forward))
}

/// The folder shown, the way back and forward (folders only).
fn way(app: &gpui_kit::Entity<crate::app::Platzwart>, cx: &mut VisualTestContext) -> (NodeId, Vec<NodeId>, Vec<NodeId>) {
    app.read_with(cx, |app, _| {
        let folders = |stack: &[crate::app::Visit]| stack.iter().map(|v| v.folder).collect();
        (app.current, folders(&app.back), folders(&app.forward))
    })
}

/// Each step of the way back keeps the search and the filters it was shown
/// with, and its menu line tells them; a step shown without has none.
/// Held down, Back opens its menu instead of going back – a short click
/// goes back as ever. The step chosen (by keyboard here) opens in a new
/// pinned Files panel, with its search and filters; the way stays as it
/// was. Right-click and Shift+Alt+← open the menus too, [Esc] closes them
/// and leaves the search alone. (The whole app in a window never shown, on
/// a folder of its own instead of the drives.)
#[gpui_kit::test]
fn back_and_forward_menus(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let files = ["fotos/strand.jpg", "fotos/notiz.txt", "musik/lied.mp3", "texte/brief.txt"];
    let (tree, [fotos, musik, texte]) = scanned("history", &files, ["fotos", "musik", "texte"]);
    let strand = tree.find_path(&tree.path(fotos).join("strand.jpg")).unwrap();
    let start = tree.root();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;

    // In "fotos": "strand", pictures only, the exclusions on. On to
    // "musik", [Esc] puts it all aside there, on to "texte".
    app.update_in(cx, |app, window, cx| {
        app.open_folder(fotos, Origin::Other, window, cx);
        let line = app.search_bar.read(cx).line.clone();
        line.update(cx, |input, cx| input.set_value("strand", window, cx));
        app.search_bar.update(cx, |bar, _| bar.chips.push(Chip { kind: search_chips::parse("*.jpg").expect("a chip"), on: true }));
        app.exclusion_editor.update(cx, |e, cx| e.restore_active(true, cx));
        app.refresh_filters(cx);
    });
    cx.run_until_parked();
    app.update_in(cx, |app, window, cx| {
        app.open_folder(musik, Origin::Other, window, cx);
        app.toggle_filters(window, cx);
        app.open_folder(texte, Origin::Other, window, cx);
        window.focus(&app.views[app.active].panel.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    assert_eq!(way(&app, cx), (texte, vec![start, fotos, musik], vec![]));
    let lines = app.read_with(cx, |app, _| {
        let tree = app.tree.clone().expect("a tree");
        let tree = tree.borrow();
        app.history_steps(false, &tree).iter().map(|v| (v.folder, options_line(&v.filters))).collect::<Vec<_>>()
    });
    assert_eq!(
        lines,
        [(musik, None), (fotos, Some("“strand” · *.jpg · Exclusions active".to_string())), (start, None)],
        "the nearest first, each with what it was shown with"
    );

    // A short click goes back; no menu.
    let back = button(cx, "history-back");
    cx.simulate_mouse_down(back, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(back, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.executor().advance_clock(HOLD * 2);
    cx.run_until_parked();
    assert_eq!(way(&app, cx), (musik, vec![start, fotos], vec![texte]), "one step back");
    assert_eq!(menu_open(&app, cx), None, "a click opens no menu");

    // Held down: not before the time, then the menu – and letting go is no step.
    cx.simulate_mouse_down(back, MouseButton::Left, Modifiers::none());
    cx.executor().advance_clock(HOLD - Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), None, "not yet");
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), Some(false), "held: Back's menu");
    cx.simulate_mouse_up(back, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(way(&app, cx), (musik, vec![start, fotos], vec![texte]), "letting go went nowhere");
    assert_eq!(menu_open(&app, cx), Some(false), "the menu stays open");

    // The first step (by keyboard): "fotos", in a new pinned panel, with
    // its search and filters.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), None, "closed");
    assert_eq!(way(&app, cx), (fotos, vec![start, fotos], vec![texte]), "the way as it was");
    let state = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| {
            let bar = app.search_bar.read(cx);
            (
                bar.line.read(cx).value().to_string(),
                bar.chips.iter().map(|c| c.kind.label()).collect::<Vec<_>>(),
                app.exclusion_editor.read(cx).is_active(),
                app.search.as_ref().map(|s| (s.scope, s.hits.contains(&strand))),
            )
        })
    };
    assert_eq!(state(cx), ("strand".into(), vec!["*.jpg".to_string()], true, Some((fotos, true))), "searched again");
    let panels = app.read_with(cx, |app, cx| {
        app.views
            .iter()
            .map(|v| (v.panel.read(cx).pinned, matches!(v.table.read(cx).delegate().mode(), ListMode::Folder(f) if *f == musik)))
            .collect::<Vec<_>>()
    });
    assert_eq!(panels.len(), 2, "a new panel");
    assert_eq!(panels[0], (false, true), "the one before keeps its folder");
    assert!(panels[1].0, "the new one is pinned");
    assert_eq!(app.read_with(cx, |app, _| app.active), 1, "and active");

    // Right-click on Forward: its menu; [Esc] closes it and leaves the search on.
    let forward = button(cx, "history-forward");
    cx.simulate_mouse_down(forward, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(forward, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), Some(true), "right-click: Forward's menu");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), None, "[Esc] closed it");
    assert_eq!(state(cx).0, "strand", "[Esc] in the menu leaves the search");

    // The keyboard: Shift+Alt+← Back's menu, Shift+Alt+→ Forward's in its
    // place; [Esc] gives the keys back to the list.
    app.update_in(cx, |app, window, cx| window.focus(&app.views[app.active].panel.focus_handle(cx), cx));
    cx.simulate_keystrokes("shift-alt-left");
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), Some(false), "Shift+Alt+←");
    cx.simulate_keystrokes("shift-alt-right");
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), Some(true), "Shift+Alt+→");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), None);
    let list_has_keys = app.update_in(cx, |app, window, cx| app.views[app.active].panel.focus_handle(cx).is_focused(window));
    assert!(list_has_keys, "the keys back in the list");
    assert_eq!(way(&app, cx), (fotos, vec![start, fotos], vec![texte]), "menus alone go nowhere");
}

/// A step from the details panel's lists or one without a search keeps
/// what it was shown with; nowhere to go, no menu opens.
#[gpui_kit::test]
fn nothing_to_list_no_menu(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (tree, [fotos, musik, _]) = scanned("history-empty", &["fotos/a.jpg", "musik/b.mp3", "texte/c.txt"], ["fotos", "musik", "texte"]);
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| {
        window.focus(&app.views[app.active].panel.focus_handle(cx), cx);
        app.open_history_menu(false, window, cx);
        app.open_history_menu(true, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(menu_open(&app, cx), None, "an empty way: no menu");

    // A list from the details panel is told by what it is.
    app.update_in(cx, |app, window, cx| {
        app.open_folder(fotos, Origin::Other, window, cx);
        app.show_files("JPG", Vec::new(), window, cx);
        app.open_folder(musik, Origin::Other, window, cx);
    });
    cx.run_until_parked();
    let line = app.read_with(cx, |app, _| app.back.last().map(|v| (v.folder, options_line(&v.filters))));
    assert_eq!(line, Some((fotos, Some("JPG: 0 files".to_string()))));
}
