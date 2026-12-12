//! The folder tree follows the Quick access entry one went in by (see
//! `crate::folder_tree::Place`).

use super::app_in_window;
use crate::app::{Origin, Platzwart};
use crate::folder_tree::Place;
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext};
use platzwart_core::NodeId;

/// The folder selected in the tree and where it is shown there, and
/// whether `node` is shown in its own place.
fn tree_at(app: &Entity<Platzwart>, node: NodeId, cx: &mut VisualTestContext) -> (Option<NodeId>, Place, bool) {
    app.read_with(cx, |app, cx| {
        let folders = app.folders.read(cx);
        let (selected, place) = folders.selected_at();
        (selected, place, folders.node_row(node).is_some())
    })
}

/// Clicked in Quick access, then on into its folders – as a double-click
/// or Enter in the list does, up, back and forward –, the tree shows them
/// below the entry, as Explorer does, not in their own place. Back and
/// forward go where a step was shown, though the folder shown now is
/// elsewhere. A path typed is shown in its own place, and so is a folder
/// outside the entry. Each Files panel keeps where its folder is shown.
/// (The whole app in a window never shown, on a folder of its own instead
/// of the drives; nothing is saved.)
#[gpui_kit::test]
fn the_tree_follows_quick_access(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let root = std::env::temp_dir().join(format!("platzwart-quick-follow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for folder in ["projekte/a/b", "anderes"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let top = tree.find_path(&root).unwrap();
    let [projekte, a, b, anderes] = ["projekte", "projekte/a", "projekte/a/b", "anderes"].map(|p| tree.find_path(&root.join(p)).unwrap());
    let (app, mut cx) = app_in_window(cx, tree);
    let cx = &mut cx;
    let in_projekte = Place::Favorite(root.join("projekte"));
    app.update(cx, |app, cx| app.folders.update(cx, |f, cx| f.pin(&root.join("projekte"), cx)));
    cx.run_until_parked();

    // A click on the entry opens its folder, shown there.
    let entry = cx.debug_bounds("folder-row-1").expect("the entry drawn");
    cx.simulate_click(entry.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(app.read_with(cx, |app, _| (app.current, app.place.clone())), (projekte, in_projekte.clone()));

    // Into "a" and on into "b": below the entry.
    for folder in [a, b] {
        app.update_in(cx, |app, window, cx| app.activate(folder, window, cx));
        assert_eq!(tree_at(&app, folder, cx), (Some(folder), in_projekte.clone(), false), "below the entry, not in its own place");
    }
    // Up: below it still, up to the entry itself; above it in its own place.
    app.update_in(cx, |app, window, cx| app.go_up(window, cx));
    assert_eq!(tree_at(&app, a, cx), (Some(a), in_projekte.clone(), false));
    app.update_in(cx, |app, window, cx| app.go_up(window, cx));
    assert_eq!(tree_at(&app, projekte, cx), (Some(projekte), in_projekte.clone(), false), "the entry itself");
    app.update_in(cx, |app, window, cx| app.go_up(window, cx));
    assert_eq!(tree_at(&app, top, cx), (Some(top), Place::Own, true), "above it: in its own place");

    // Back from there: below the entry, where it was shown; forward: in
    // its own place again; back twice: "a", below the entry.
    app.update_in(cx, |app, window, cx| app.go_history(false, window, cx));
    assert_eq!(tree_at(&app, projekte, cx), (Some(projekte), in_projekte.clone(), false), "back: where it was shown");
    app.update_in(cx, |app, window, cx| app.go_history(true, window, cx));
    assert_eq!(tree_at(&app, top, cx), (Some(top), Place::Own, true));
    app.update_in(cx, |app, window, cx| {
        app.go_history(false, window, cx);
        app.go_history(false, window, cx);
    });
    assert_eq!(tree_at(&app, a, cx), (Some(a), in_projekte.clone(), false));

    // "b" typed into the address: in its own place, though it lies inside.
    app.update_in(cx, |app, window, cx| {
        let path = root.join("projekte").join("a").join("b").display().to_string();
        app.address.update(cx, |input, cx| input.set_value(path, window, cx));
        app.go_to_typed_path(window, cx);
    });
    assert_eq!(app.read_with(cx, |app, _| app.current), b);
    assert_eq!(tree_at(&app, b, cx), (Some(b), Place::Own, true), "typed: in its own place");
    // Back to "a": selected below the entry, where it was shown (its own
    // place stays unfolded down to "b").
    app.update_in(cx, |app, window, cx| app.go_history(false, window, cx));
    assert_eq!(tree_at(&app, a, cx), (Some(a), in_projekte.clone(), true));

    // A second Files panel, in "anderes" (outside: in its own place).
    // Brought to the front, each panel's folder is shown where it was.
    app.update_in(cx, |app, window, cx| {
        app.new_view(window, cx);
        app.open_folder(anderes, Origin::Other, window, cx);
    });
    assert_eq!(tree_at(&app, anderes, cx), (Some(anderes), Place::Own, true));
    app.update(cx, |app, cx| app.activate_view(0, cx));
    assert_eq!(tree_at(&app, a, cx), (Some(a), in_projekte.clone(), true), "the first panel's folder, below the entry");
    app.update(cx, |app, cx| app.activate_view(1, cx));
    assert_eq!(tree_at(&app, anderes, cx), (Some(anderes), Place::Own, true));
}
