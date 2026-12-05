use super::app_in_window;
use gpui_kit::{ClipboardItem, Focusable as _, TestAppContext, VisualTestContext};

fn paste(cx: &mut VisualTestContext, text: &str) {
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.to_string())));
    cx.dispatch_action(gpui_kit::component::input::Paste);
    cx.run_until_parked();
}

/// A list pasted into the search line opens the search terms, a term
/// per line; words with spaces only stay one term in the line (the
/// whole app in a window never shown, the test platform's clipboard).
#[gpui_kit::test]
fn a_pasted_list_becomes_search_terms(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let root = std::env::temp_dir().join(format!("platzwart-paste-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("rechnung.txt"), "x").unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| window.focus(&app.search_bar.read(cx).line.focus_handle(cx), cx));

    paste(cx, "zwei worte");
    app.read_with(cx, |app, cx| {
        assert!(!app.search_bar.read(cx).expanded);
        assert_eq!(app.search_bar.read(cx).line.read(cx).value(), "zwei worte");
    });

    app.update_in(cx, |app, window, cx| {
        let line = app.search_bar.read(cx).line.clone();
        line.update(cx, |i, cx| i.set_value("", window, cx));
    });
    paste(cx, "rechnung\r\nangebot mahnung\r\n");
    app.read_with(cx, |app, cx| {
        assert!(app.search_bar.read(cx).expanded, "the terms opened");
        assert_eq!(app.search_bar.read(cx).terms.read(cx).values(cx), ["rechnung", "angebot", "mahnung"]);
        assert_eq!(app.search_bar.read(cx).line.read(cx).value(), "");
    });
}
