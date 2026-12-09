//! Copied in a remote panel, pasted in the Files panel.

use super::app_in_window;
use crate::app::Origin;
use crate::remote_panel::RemotePanel;
use crate::remote_panel::test_host::{host, ready};
use gpui_kit::component::dock::PanelId;
use gpui_kit::{AppContext as _, Focusable as _, TestAppContext};

/// Ctrl+C in a remote panel, Ctrl+V in the Files panel: the host's
/// entries are downloaded into the folder shown (the whole app in a window
/// never shown; the host is the SSH server in the test process, the
/// clipboard the test platform's).
#[gpui_kit::test]
fn copied_on_the_host_pasted_in_the_files_panel(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let local = std::env::temp_dir().join(format!("platzwart-remote-clip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&local);
    std::fs::create_dir_all(local.join("lokal")).unwrap();
    let tree = platzwart_core::scan(&local).unwrap();
    let lokal = tree.find_path(&local.join("lokal")).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    let host = host("clip-app");
    let panel = app.update_in(cx, |app, window, cx| {
        app.open_folder(lokal, Origin::Other, window, cx);
        let panel = cx.new(|cx| RemotePanel::on_host(&host, window, cx));
        app.add_remote_panel(panel.clone(), window, cx);
        panel
    });
    assert!(ready(&panel, cx), "{}", panel.read_with(cx, |p, _| p.not_ready()));
    panel.update_in(cx, |p, window, cx| window.focus(&p.focus_handle(cx), cx));
    cx.simulate_keystrokes("end ctrl-c");
    assert_eq!(panel.read_with(cx, |p, _| p.selected_names()), ["liesmich.txt"]);

    // To the Files panel's tab, and paste.
    app.update_in(cx, |app, window, cx| {
        let files = app.views[app.active].panel.clone();
        app.dock.update(cx, |area, cx| area.select_panel(PanelId::from(files.entity_id()), window, cx));
        window.focus(&files.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-v");
    assert!(ready(&panel, cx));
    assert_eq!(std::fs::read_to_string(local.join("lokal/liesmich.txt")).ok().as_deref(), Some("Hallo"));
    std::fs::remove_dir_all(&local).ok();
    std::fs::remove_dir_all(&host.dir).ok();
}
