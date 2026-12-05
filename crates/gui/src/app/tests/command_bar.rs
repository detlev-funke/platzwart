use super::app_in_window;
use gpui_kit::{TestAppContext, VisualTestContext, px, size};

/// Draws a few frames (here frames come on demand only) and tells
/// whether the panel buttons are in the command bar.
fn panel_buttons_shown(cx: &mut VisualTestContext, width: f32) -> bool {
    cx.simulate_resize(size(px(width), px(800.)));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    cx.debug_bounds("panel-buttons").is_some()
}

/// Without room in the command bar the buttons that open panels go;
/// with room again they come back (the whole app in a window never
/// shown, on a folder of its own instead of the drives).
#[gpui_kit::test]
fn panel_buttons_go_when_the_bar_is_full(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let root = std::env::temp_dir().join(format!("platzwart-bar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "x").unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let (_app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;

    assert!(panel_buttons_shown(cx, 2000.), "room enough");
    assert!(!panel_buttons_shown(cx, 900.), "too narrow");
    assert!(!panel_buttons_shown(cx, 905.), "still too narrow – no flickering");
    assert!(panel_buttons_shown(cx, 2000.), "back with room");
}
