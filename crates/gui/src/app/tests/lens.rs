use super::app_in_window;
use gpui_kit::{TestAppContext, VisualTestContext};
use platzwart_core::search::Exclusions;

/// A folder given by its whole path (a chip as `C:\Daten\Cache/`): the
/// window leaves out only that one, not another of the same name.
#[gpui_kit::test]
fn a_folder_left_out_by_its_path(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let root = std::env::temp_dir().join(format!("platzwart-lens-path-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (dir, size) in [("a", 100), ("b", 10)] {
        std::fs::create_dir_all(root.join(dir).join("cache")).unwrap();
        std::fs::write(root.join(dir).join("cache").join("x.bin"), vec![0u8; size]).unwrap();
    }
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    let chip = format!("{}/", root.join("a").join("cache").display());
    let (kind, value) = Exclusions::classify(&chip).unwrap();
    let mut exclusions = Exclusions::default();
    exclusions.add(kind, value);
    app.update(cx, |app, cx| app.apply_exclusions(exclusions.into(), cx));
    cx.run_until_parked();
    let shown = app.read_with(cx, |app, _| {
        let tree = app.tree.clone().expect("a tree");
        let shown = tree.borrow();
        let top = shown.find_path(&root).expect("the top");
        (shown.node(top).size, shown.find_path(&root.join("a").join("cache")).is_some(), shown.find_path(&root.join("b").join("cache")).is_some())
    });
    assert_eq!(shown, (10, false, true));
}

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
