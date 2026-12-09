//! Entries dragged out of a remote panel into local folders.

use super::app_in_window;
use crate::app::Origin;
use crate::remote_panel::RemotePanel;
use crate::remote_panel::test_host::{host, ready};
use gpui_kit::component::Placement;
use gpui_kit::component::dock::{DockPlacement, InsertTarget, PanelId};
use gpui_kit::{AppContext as _, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px, size};

/// Remote entries dragged onto a folder in the Files panel, onto one in
/// the folder tree, or onto the Files panel's empty area are downloaded
/// there – folders with what they hold; dragged from a selection, all of
/// it, which stays selected (the whole app in a window never shown, the
/// remote panel beside the Files panel; the host is the SSH server in the
/// test process).
#[gpui_kit::test]
fn remote_entries_dragged_into_local_folders_are_downloaded(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let local = std::env::temp_dir().join(format!("platzwart-remote-drag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&local);
    std::fs::create_dir_all(local.join("lokal/unter")).unwrap();
    std::fs::create_dir_all(local.join("ziel")).unwrap();
    let tree = platzwart_core::scan(&local).unwrap();
    let (lokal, ziel) = (tree.find_path(&local.join("lokal")).unwrap(), tree.find_path(&local.join("ziel")).unwrap());
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    cx.simulate_resize(size(px(1400.), px(800.)));
    let host = host("drag-out");
    std::fs::write(host.root.join("docs/a.txt"), "aus docs").unwrap();
    let panel = app.update_in(cx, |app, window, cx| {
        app.open_folder(lokal, Origin::Other, window, cx);
        let panel = cx.new(|cx| RemotePanel::on_host(&host, window, cx));
        app.add_remote_panel(panel.clone(), window, cx);
        // Beside the Files panel, not a tab behind it.
        let files = PanelId::from(app.views[app.active].panel.entity_id());
        app.dock.update(cx, |area, cx| {
            let node = area.layout(DockPlacement::Center).and_then(|tree| tree.find_panel_node(files)).expect("the Files panel's place");
            area.move_panel(PanelId::from(panel.entity_id()), InsertTarget::Split { node, placement: Placement::Right, size: None }, window, cx);
        });
        panel
    });
    assert!(ready(&panel, cx), "{}", panel.read_with(cx, |p, _| p.not_ready()));
    cx.run_until_parked();
    assert_eq!(panel.read_with(cx, |p, _| p.shown_folder().1), ["docs", "liesmich.txt"]);
    let bounds = |cx: &mut VisualTestContext, selector: String| cx.debug_bounds(selector.leak()).expect("drawn").center();
    let drag = |cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>| {
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        for step in 1..=3 {
            cx.simulate_mouse_move(from + point(px(0.), px(8. * step as f32)), Some(MouseButton::Left), Modifiers::none());
        }
        cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        assert!(ready(&panel, cx));
        cx.run_until_parked();
    };
    let read = |path: &str| std::fs::read_to_string(local.join(path)).ok();

    // A folder onto a folder in the Files panel.
    let (docs, unter) = (bounds(cx, "remote-row-0".into()), bounds(cx, "row-0".into()));
    drag(cx, docs, unter);
    assert_eq!(read("lokal/unter/docs/a.txt").as_deref(), Some("aus docs"));

    // A file onto a folder in the folder tree.
    let row = app.read_with(cx, |app, cx| app.folders.read(cx).node_row(ziel)).expect("“ziel” in the folder tree");
    let (liesmich, ziel_row) = (bounds(cx, "remote-row-1".into()), bounds(cx, format!("folder-row-{row}")));
    drag(cx, liesmich, ziel_row);
    assert_eq!(read("ziel/liesmich.txt").as_deref(), Some("Hallo"));

    // Both selected, onto the empty area below the Files panel's rows:
    // both into the folder shown, and both stay selected.
    let liesmich = bounds(cx, "remote-row-1".into());
    cx.simulate_click(docs, Modifiers::none());
    cx.simulate_click(liesmich, Modifiers::control());
    cx.run_until_parked();
    assert_eq!(panel.read_with(cx, |p, _| p.selected_names()), ["docs", "liesmich.txt"]);
    let below = unter + point(px(0.), px(300.));
    drag(cx, liesmich, below);
    assert_eq!(read("lokal/liesmich.txt").as_deref(), Some("Hallo"));
    assert_eq!(read("lokal/docs/a.txt").as_deref(), Some("aus docs"));
    assert_eq!(panel.read_with(cx, |p, _| p.selected_names()), ["docs", "liesmich.txt"]);
    std::fs::remove_dir_all(&local).ok();
    std::fs::remove_dir_all(&host.dir).ok();
}
