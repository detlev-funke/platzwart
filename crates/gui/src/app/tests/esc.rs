use super::app_in_window;
use crate::app::Origin;
use crate::search_chips::{self, Chip};
use gpui_kit::{Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};

/// [Esc] puts the search, its chips and the exclusions aside – the
/// list shows the folder again – and [Esc] again brings them back, the
/// search where it ran. While a file is dragged, [Esc] only calls the
/// drag off (the whole app in a window never shown, on a folder of its
/// own instead of the drives).
#[gpui_kit::test]
fn esc_puts_the_filters_aside_and_back(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let root = std::env::temp_dir().join(format!("platzwart-esc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for file in ["fotos/strand.jpg", "fotos/notiz.txt", "musik/lied.mp3"] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let fotos = tree.find_path(&root.join("fotos")).unwrap();
    let strand = tree.find_path(&root.join("fotos/strand.jpg")).unwrap();
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;

    // In "fotos": "strand", pictures only, the exclusions on.
    app.update_in(cx, |app, window, cx| {
        app.open_folder(fotos, Origin::Other, window, cx);
        let line = app.search_bar.read(cx).line.clone();
        line.update(cx, |input, cx| input.set_value("strand", window, cx));
        app.search_bar.update(cx, |bar, _| bar.chips.push(Chip { kind: search_chips::parse("*.jpg").expect("a chip"), on: true }));
        app.exclusion_editor.update(cx, |e, cx| e.restore_active(true, cx));
        app.refresh_filters(cx);
        window.focus(&app.views[app.active].panel.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let state = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| {
            let search = app.search.as_ref().map(|s| (s.scope, s.hits.contains(&strand)));
            let bar = app.search_bar.read(cx);
            let line = bar.line.read(cx).value().to_string();
            (search, line, bar.chips.len(), app.exclusion_editor.read(cx).is_active(), app.flat)
        })
    };
    assert_eq!(state(cx), (Some((fotos, true)), "strand".into(), 1, true, true), "searched, flat");

    // While dragging, [Esc] only calls the drag off.
    let name = cx.debug_bounds("name-0").expect("the first name drawn");
    cx.simulate_mouse_down(name.center(), MouseButton::Left, Modifiers::none());
    for step in 1..=3 {
        cx.simulate_mouse_move(name.center() + point(px(0.), px(8. * step as f32)), Some(MouseButton::Left), Modifiers::none());
    }
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "dragging");
    cx.simulate_keystrokes("escape");
    assert!(!cx.update(|_, cx| cx.has_active_drag()), "[Esc] ended the drag");
    assert_eq!(state(cx), (Some((fotos, true)), "strand".into(), 1, true, true), "the search stays");
    cx.simulate_mouse_up(name.center() + point(px(0.), px(24.)), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    cx.simulate_keystrokes("escape");
    assert_eq!(state(cx), (None, String::new(), 0, false, false), "all off");
    assert!(app.read_with(cx, |app, _| app.message.is_some()), "told how they come back");

    cx.simulate_keystrokes("escape");
    assert_eq!(state(cx), (Some((fotos, true)), "strand".into(), 1, true, true), "all back");

    // And off again, from the search field; with nothing on and
    // nothing aside, Esc does nothing.
    app.update_in(cx, |app, window, cx| window.focus(&app.search_bar.read(cx).line.focus_handle(cx), cx));
    cx.simulate_keystrokes("escape");
    assert_eq!(state(cx).0, None);
    app.update(cx, |app, _| app.parked = None);
    cx.simulate_keystrokes("escape");
    assert_eq!(state(cx), (None, String::new(), 0, false, false));
}
