use super::app_in_window;
use gpui_kit::{TestAppContext, VisualTestContext};
use platzwart_core::search::Exclusions;

/// What the window's exclusions leave out is still kept up to date in
/// the index (other windows see it): a hidden file that was deleted
/// goes from it as well.
#[gpui_kit::test]
fn upkeep_reaches_what_is_left_out(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let root = std::env::temp_dir().join(format!("platzwart-lens-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.log"), vec![0u8; 100]).unwrap();
    std::fs::write(root.join("b.txt"), vec![0u8; 10]).unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    app.update(cx, |app, cx| app.apply_exclusions(Exclusions { extensions: vec!["log".into()], ..Default::default() }.into(), cx));
    cx.run_until_parked();
    let sizes = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, _| {
            let tree = app.tree.clone().expect("a tree");
            let (shown, whole) = (tree.borrow(), tree.whole());
            (shown.node(shown.root()).size, whole.node(whole.root()).size)
        })
    };
    assert_eq!(sizes(cx), (10, 110), "the window leaves the log out, the index keeps it");

    app.update_in(cx, |app, window, cx| app.deleted(vec![root.join("a.log")], Vec::new(), Ok(()), false, 0, false, window, cx));
    assert_eq!(sizes(cx), (10, 10), "gone from the index too");
}
