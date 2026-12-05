use super::app_in_window;
use crate::app::{DRAGGED_OUT, Origin};
use gpui_kit::{Modifiers, MouseButton, TestAppContext, point, px, size};

/// A file dragged past the window's edge goes on to Windows' own drag
/// (here only noted down) and gpui's drag ends; inside the window it
/// stays gpui's (the whole app in a window never shown).
#[gpui_kit::test]
fn a_drag_past_the_edge_leaves_the_window(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let root = std::env::temp_dir().join(format!("platzwart-drag-out-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for file in ["fotos/notiz.txt", "fotos/strand.jpg"] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let fotos = tree.find_path(&root.join("fotos")).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    cx.simulate_resize(size(px(1200.), px(800.)));
    app.update_in(cx, |app, window, cx| app.open_folder(fotos, Origin::Other, window, cx));
    cx.run_until_parked();

    let name = cx.debug_bounds("name-0").expect("the first name drawn");
    cx.simulate_mouse_down(name.center(), MouseButton::Left, Modifiers::none());
    for step in 1..=3 {
        cx.simulate_mouse_move(name.center() + point(px(0.), px(8. * step as f32)), Some(MouseButton::Left), Modifiers::none());
    }
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "dragged inside the window");
    assert!(DRAGGED_OUT.with_borrow(|d| d.is_empty()));

    cx.simulate_mouse_move(point(px(-20.), name.center().y), Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.has_active_drag()), "gpui's drag ended");
    assert_eq!(DRAGGED_OUT.with_borrow(|d| d.clone()), [vec![root.join("fotos").join("notiz.txt")]]);
}
