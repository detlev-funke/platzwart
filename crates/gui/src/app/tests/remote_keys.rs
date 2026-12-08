//! The window's keys while a remote panel has the focus.

use super::app_in_window;
use crate::app::Origin;
use crate::remote_panel::RemotePanel;
use crate::remote_panel::test_host::{host, ready};
use gpui_kit::component::dock::PanelId;
use gpui_kit::{AppContext as _, Focusable as _, Modifiers, MouseButton, NavigationDirection, TestAppContext, VisualTestContext, px, size};

/// F5, Ctrl+Shift+N and Alt+←/→/↑ in a remote panel are meant for the
/// host: its folder read again, a folder made there (named in place),
/// back, forward and up there – the mouse's side buttons too.
/// Ctrl+Alt+N (a text document) makes nothing, and Escape in the panel's
/// address field leaves the Files panel's search alone. Back in the Files
/// panel the keys are its own again (the whole app in a window never
/// shown, on a folder of the test's own; the host is the SSH server in
/// the test process).
#[gpui_kit::test]
fn window_keys_go_to_the_remote_panel(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let local = std::env::temp_dir().join(format!("platzwart-remote-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&local);
    std::fs::create_dir_all(local.join("lokal")).unwrap();
    let tree = platzwart_core::scan(&local).unwrap();
    let lokal = tree.find_path(&local.join("lokal")).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    cx.simulate_resize(size(px(1200.), px(800.)));
    let host = host("window-keys");
    let panel = app.update_in(cx, |app, window, cx| {
        app.open_folder(lokal, Origin::Other, window, cx);
        let panel = cx.new(|cx| RemotePanel::on_host(&host, window, cx));
        app.add_remote_panel(panel.clone(), window, cx);
        panel
    });
    assert!(ready(&panel, cx), "{}", panel.read_with(cx, |p, _| p.not_ready()));
    let shown = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.shown_folder());
    let edited = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.name_edited());
    let local_names = || std::fs::read_dir(local.join("lokal")).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>();
    panel.update_in(cx, |p, window, cx| window.focus(&p.focus_handle(cx), cx));

    // F5: the host's folder read again.
    std::fs::write(host.root.join("neu.txt"), "x").unwrap();
    cx.simulate_keystrokes("f5");
    assert!(ready(&panel, cx));
    assert!(shown(cx).1.contains(&"neu.txt".to_string()), "{:?}", shown(cx));

    // Ctrl+Shift+N: a folder on the host, named in place; Escape takes it
    // away again. Ctrl+Alt+N: nothing, here or there.
    let new_folder = tr!("New folder");
    cx.simulate_keystrokes("ctrl-shift-n");
    assert!(ready(&panel, cx));
    assert!(host.root.join(new_folder).is_dir(), "made on the host");
    assert_eq!(edited(cx).as_deref(), Some(new_folder));
    cx.simulate_keystrokes("escape");
    assert!(ready(&panel, cx));
    assert!(!host.root.join(new_folder).exists());
    cx.simulate_keystrokes("ctrl-alt-n");
    assert!(ready(&panel, cx));
    assert!(local_names().is_empty(), "nothing made in the Files panel: {:?}", local_names());
    assert!(app.read_with(cx, |app, _| app.fresh.is_none()));

    // Alt+↑: up on the host, the Files panel stays where it is.
    cx.simulate_keystrokes("home enter");
    assert!(ready(&panel, cx));
    assert_eq!(shown(cx).0, "/docs");
    cx.simulate_keystrokes("alt-up");
    assert!(ready(&panel, cx));
    assert_eq!(shown(cx).0, "/");
    assert_eq!(app.read_with(cx, |app, _| app.current), lokal, "the Files panel did not go up");

    // Alt+← / →, the mouse's side buttons: back and forward on the host.
    let not_local = "the Files panel did not go back or forward";
    cx.simulate_keystrokes("alt-left");
    assert!(ready(&panel, cx));
    assert_eq!(shown(cx).0, "/docs", "back on the host");
    cx.simulate_keystrokes("alt-right");
    assert!(ready(&panel, cx));
    assert_eq!(shown(cx).0, "/");
    assert_eq!(app.read_with(cx, |app, _| app.current), lokal, "{not_local}");
    let row = cx.debug_bounds("remote-row-0").expect("the host's rows drawn").center();
    cx.simulate_mouse_down(row, MouseButton::Navigate(NavigationDirection::Back), Modifiers::none());
    cx.simulate_mouse_up(row, MouseButton::Navigate(NavigationDirection::Back), Modifiers::none());
    assert!(ready(&panel, cx));
    assert_eq!(shown(cx).0, "/docs");
    assert_eq!(app.read_with(cx, |app, _| app.current), lokal, "{not_local}");

    // Escape in the remote panel's address field: the Files panel's
    // search stays.
    app.update_in(cx, |app, window, cx| {
        let line = app.search_bar.read(cx).line.clone();
        line.update(cx, |input, cx| input.set_value("strand", window, cx));
        app.refresh_filters(cx);
    });
    cx.run_until_parked();
    assert!(app.read_with(cx, |app, _| app.search.is_some()), "searching");
    panel.update_in(cx, |p, window, cx| window.focus(&p.address_focus(cx), cx));
    cx.simulate_keystrokes("escape");
    assert!(app.read_with(cx, |app, _| app.search.is_some()), "the search stays");

    // In the Files panel (its tab chosen, beside the host's): its own again.
    app.update_in(cx, |app, window, cx| {
        let files = app.views[app.active].panel.clone();
        app.dock.update(cx, |area, cx| area.select_panel(PanelId::from(files.entity_id()), window, cx));
        window.focus(&files.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert!(app.read_with(cx, |app, _| app.search.is_none()), "Escape: the search aside");
    cx.simulate_keystrokes("ctrl-shift-n");
    cx.run_until_parked();
    assert!(local.join("lokal").join(new_folder).is_dir(), "a folder in the Files panel: {:?}", local_names());
    assert!(!host.root.join(new_folder).exists(), "none on the host");
    std::fs::remove_dir_all(&local).ok();
    std::fs::remove_dir_all(&host.dir).ok();
}
