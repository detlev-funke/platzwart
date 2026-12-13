//! The window's tests: the whole app in a window never shown (see
//! [`app_in_window`]), one module per area.

use super::{Platzwart, leaves};
use gpui_kit::{AppContext as _, Entity};

mod archive_password;
mod archive_test;
mod background;
mod command_bar;
#[cfg(windows)]
mod drag_out;
mod drop_menu;
mod extract_conflicts;
mod esc;
mod history_menu;
mod lens;
mod network;
mod operations;
mod own_change;
#[cfg(windows)]
mod own_console;
mod paste;
mod previews;
mod quick_access;
mod tables;
mod update;
mod remote_clip;
mod remote_drag;
mod remote_keys;
mod watch;
mod window;

/// A list from the details panel ends where its folder is left: above
/// it or beside it, not below it.
#[test]
fn leaving_a_folder() {
    let root = std::env::temp_dir().join(format!("platzwart-leaves-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("fotos/2024")).unwrap();
    std::fs::create_dir_all(root.join("musik")).unwrap();
    let tree = platzwart_core::scan(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let at = |path: &str| tree.find_path(&root.join(path)).unwrap();
    let (top, fotos) = (tree.node(tree.root()).first_child, at("fotos"));
    assert!(!leaves(&tree.view(platzwart_core::ALL), fotos, fotos), "the folder itself");
    assert!(!leaves(&tree.view(platzwart_core::ALL), fotos, at("fotos/2024")), "a folder inside");
    assert!(leaves(&tree.view(platzwart_core::ALL), fotos, top), "the parent");
    assert!(leaves(&tree.view(platzwart_core::ALL), fotos, tree.root()), "This PC");
    assert!(leaves(&tree.view(platzwart_core::ALL), fotos, at("musik")), "a sibling");
}

/// The whole app in a window never shown, on `tree` instead of the drives.
fn app_in_window(cx: &mut gpui_kit::TestAppContext, tree: platzwart_core::FsTree) -> (Entity<Platzwart>, gpui_kit::VisualTestContext) {
    let mut app = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| {
            let mut platzwart = Platzwart::new(window, cx);
            platzwart.use_tree(tree, window, cx);
            platzwart
        });
        app = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let cx = gpui_kit::VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    (app.expect("the app"), cx)
}
