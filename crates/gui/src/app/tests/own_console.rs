use super::app_in_window;
use crate::app::PanelKind;
use crate::console_panel::command_prompt;
use gpui_kit::TestAppContext;
use gpui_kit::component::dock::{DockPlacement, PanelId};

/// A console tab made a panel of its own joins the dock as a tab beside
/// the console; its last tab closed, the panel goes (the whole app in a
/// window never shown, a Command Prompt in a pseudo console).
#[gpui_kit::test]
fn a_console_tab_joins_the_dock_beside_the_console(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The shell answers from threads of its own.
    cx.executor().allow_parking();
    let dir = std::env::temp_dir().join(format!("platzwart-own-console-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("a")).unwrap();
    let tree = platzwart_core::scan(&dir).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| {
        let folder = dir.clone();
        app.console.update(cx, |c, cx| c.start(command_prompt(), folder, window, cx));
        app.set_panel_open(PanelKind::Console, true, window, cx);
    });
    cx.run_until_parked();
    app.update(cx, |app, cx| app.console.update(cx, |c, cx| c.detach(0, cx)));
    cx.run_until_parked();

    let places = [DockPlacement::Bottom, DockPlacement::Center, DockPlacement::Left, DockPlacement::Right];
    let (main, own) = app.read_with(cx, |app, cx| {
        let area = app.dock.read(cx);
        let group = |id: PanelId| places.into_iter().find_map(|p| area.layout(p).and_then(|tree| tree.find_panel_node(id)));
        assert_eq!(app.own_consoles.len(), 1, "one panel of its own");
        let own = PanelId::from(app.own_consoles[0].0.entity_id());
        (group(PanelId::from(app.console.entity_id())), group(own))
    });
    assert!(main.is_some(), "the console is in the dock");
    assert_eq!(own, main, "a tab beside the console");

    let own = app.read_with(cx, |app, _| app.own_consoles[0].0.clone());
    let own_id = PanelId::from(own.entity_id());
    own.update(cx, |c, cx| c.close(0, cx));
    cx.run_until_parked();
    app.read_with(cx, |app, cx| {
        assert!(app.own_consoles.is_empty());
        assert!(app.dock.read(cx).panel(own_id).is_none(), "gone from the dock");
    });
    std::fs::remove_dir_all(&dir).ok();
}
