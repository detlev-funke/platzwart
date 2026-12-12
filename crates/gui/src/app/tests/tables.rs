//! Every table is drawn as the Files panel's (see `crate::tables`): the
//! list, an archive in the preview and the Changes panel in one window,
//! at 100 % and zoomed to 150 %.

use std::time::{Duration, Instant, SystemTime};

use super::drop_menu::{app_on_made, drawn, zip_of};
use super::own_change::tick;
use crate::app::PanelKind;
use crate::tables::assert_drawn_alike;
use gpui_kit::{Pixels, TestAppContext, VisualTestContext};
use platzwart_core::activity::{Activity, Heard, Kind, SystemPlaces};

/// From the top of row 0 to the top of row 1, the rows drawn as
/// `{prefix}0`, `{prefix}1`.
fn pitch(cx: &mut VisualTestContext, prefix: &str) -> Pixels {
    let mut top = |row: usize| {
        let selector = format!("{prefix}{row}");
        cx.debug_bounds(selector.clone().leak()).unwrap_or_else(|| panic!("{selector} drawn")).top()
    };
    let first = top(0);
    top(1) - first
}

/// The list, the archive's table in the preview and the Changes panel,
/// each with two rows: the same text size, the same row height – and
/// zoomed, all of them larger alike.
#[gpui_kit::test]
fn every_table_is_drawn_alike(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "tables-alike", |root| {
        zip_of(&root.join("paket.zip"), &[("a.txt", "a"), ("b.txt", "b")]);
        std::fs::write(root.join("c.txt"), "c").unwrap();
    });
    let cx = &mut cx;
    cx.update(|_, cx| crate::changes::set_places(SystemPlaces::new(Vec::new(), None), cx));
    app.update_in(cx, |app, window, cx| {
        app.set_panel_open(PanelKind::Preview, true, window, cx);
        app.set_panel_open(PanelKind::Changes, true, window, cx);
    });
    let zip = root.join("paket.zip");
    let preview = app.read_with(cx, |app, _| app.preview.clone());
    // Selected in the list: the preview shows it.
    let node = app.read_with(cx, |app, _| app.tree.clone().unwrap().whole().find_path(&zip).expect("the archive in the tree"));
    app.update(cx, |app, cx| app.select_in_list(node, cx));
    let activity = app.read_with(cx, |app, cx| app.index.read(cx).activity().clone());
    let heard = [root.join("c.txt"), root.join("d.txt")].map(|path| Heard::File { path, kind: Kind::Modified, size: 1 });
    Activity::lock(&activity).take(&heard, Instant::now(), SystemTime::now());
    app.update(cx, |app, cx| app.changes.update(cx, |p, cx| p.refresh(cx)));

    let archive_rows = |cx: &mut VisualTestContext| {
        preview.read_with(cx, |p, cx| p.archive_table().map_or(0, |t| t.read(cx).delegate().paths().len()))
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while archive_rows(cx) < 2 {
        assert!(Instant::now() < deadline, "the archive listed in the preview: {:?}", preview.read_with(cx, |p, _| p.shown().map(|p| p.to_path_buf())));
        std::thread::sleep(Duration::from_millis(20));
        tick(cx);
    }
    let changes_rows = app.read_with(cx, |app, cx| app.changes.read(cx).table().read(cx).delegate().paths().len());
    assert_eq!(changes_rows, 2, "two files in the Changes panel");

    for zoom in [1.0, 1.5] {
        cx.update(|window, cx| crate::zoom::set(zoom, window, cx));
        drawn(cx);
        let (list, archive, changes) = cx.update(|window, cx| {
            let app = app.read(cx);
            let list = app.views[app.active].table.read(cx).delegate().text_size(window);
            let archive = preview.read(cx).archive_table().expect("the archive's table").read(cx).delegate().text_size(window);
            let changes = app.changes.read(cx).table().read(cx).delegate().text_size(window);
            (list, archive, changes)
        });
        let pitches = [pitch(cx, "row-"), pitch(cx, "archive-row-"), pitch(cx, "changes-row-")];
        cx.update(|window, cx| {
            let at = format!("at {} %", zoom * 100.);
            assert_drawn_alike(&format!("the list {at}"), list, pitches[0], window, cx);
            assert_drawn_alike(&format!("the archive {at}"), archive, pitches[1], window, cx);
            assert_drawn_alike(&format!("the Changes panel {at}"), changes, pitches[2], window, cx);
        });
    }
    let _ = std::fs::remove_dir_all(&root);
}
