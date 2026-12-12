//! "Test archive": each archive is read through, its checksums checked,
//! nothing written; the status line tells what was found. The whole app in
//! a window never shown, on folders of their own under %TEMP%.

use std::fs;
use std::path::Path;

use super::drop_menu::{app_on_made, drawn, zip_of};
use super::own_change::until;
use crate::app::Platzwart;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use platzwart_archive::testing::{Locked, locked};

const WHOLE: &str = "Hallo Welt, ganz heil und unversehrt";

/// "heil.zip" whole, "kaputt.zip" the same with a byte of its file changed.
fn archives(root: &Path) {
    zip_of(&root.join("heil.zip"), &[("a.txt", WHOLE)]);
    zip_of(&root.join("kaputt.zip"), &[("a.txt", WHOLE)]);
    let path = root.join("kaputt.zip");
    let mut bytes = fs::read(&path).unwrap();
    let at = bytes.windows(WHOLE.len()).position(|w| w == WHOLE.as_bytes()).expect("stored as it is");
    bytes[at + 6] ^= 0x20;
    fs::write(&path, bytes).unwrap();
}

/// Everything in `root`, all the way down.
fn everything(root: &Path) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path.clone());
            }
            found.push(path.strip_prefix(root).unwrap().display().to_string());
        }
    }
    found.sort();
    found
}

/// Tests `names` in `root`; the status line once all are done.
fn test(app: &Entity<Platzwart>, cx: &mut VisualTestContext, root: &Path, names: &[&str]) -> String {
    app.update(cx, |app, _| app.message = None);
    let archives = names.iter().map(|name| root.join(name)).collect();
    app.update_in(cx, |app, window, cx| app.test_these(archives, window, cx));
    drawn(cx);
    until(app, cx, &[], "tested", |cx| app.read_with(cx, |app, _| app.message.is_some()));
    app.read_with(cx, |app, _| app.message.clone().unwrap_or_default().to_string())
}

/// A whole archive: intact, with its files and size; a damaged one names
/// the file and what is wrong with it; tested together, the line names the
/// damaged one only. Nothing is written anywhere.
#[gpui_kit::test]
fn testing_tells_whether_an_archive_is_whole(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "archive-test", archives);
    let cx = &mut cx;
    let before = everything(&root);

    let whole = test(&app, cx, &root, &["heil.zip"]);
    let size = platzwart_core::format::bytes(WHOLE.len() as u64);
    assert_eq!(whole, trn!(1, "{name} is intact: {n} file, {size}", "{name} is intact: {n} files, {size}", name = "heil.zip", size = size));

    let damaged = test(&app, cx, &root, &["kaputt.zip"]);
    assert!(damaged.starts_with("kaputt.zip") && damaged.contains("a.txt"), "{damaged}");
    assert_ne!(damaged, whole.replace("heil", "kaputt"), "not intact");

    let both = test(&app, cx, &root, &["heil.zip", "kaputt.zip"]);
    let expected = trn!(1, "{n} of {total} archives not intact – {faults}", "{n} of {total} archives not intact – {faults}", total = 2, faults = damaged);
    assert_eq!(both, expected);

    assert_eq!(everything(&root), before, "nothing written");
    assert!(app.read_with(cx, |app, _| app.jobs.is_empty()), "no job left");
    let _ = fs::remove_dir_all(&root);
}

/// A locked archive asks for its password, as extracting does (a password
/// of its own: the session keeps those entered).
#[gpui_kit::test]
fn testing_a_locked_archive_asks_for_its_password(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "archive-test-locked", |root| {
        let files: &[(&str, &[u8])] = &[("a.txt", WHOLE.as_bytes())];
        locked(&root.join("tresor.7z"), files, Locked::SevenZ { names: true }, "Test-geheim-4");
    });
    let cx = &mut cx;
    app.update_in(cx, |app, window, cx| app.test_these(vec![root.join("tresor.7z")], window, cx));
    drawn(cx);
    assert!(cx.update(|window, cx| window.has_active_dialog(cx)), "asked");
    cx.simulate_input("Test-geheim-4");
    cx.simulate_keystrokes("enter");
    drawn(cx);
    until(&app, cx, &[], "tested", |cx| app.read_with(cx, |app, _| app.message.is_some()));
    let line = app.read_with(cx, |app, _| app.message.clone().unwrap_or_default().to_string());
    let size = platzwart_core::format::bytes(WHOLE.len() as u64);
    assert_eq!(line, trn!(1, "{name} is intact: {n} file, {size}", "{name} is intact: {n} files, {size}", name = "tresor.7z", size = size));
    let _ = fs::remove_dir_all(&root);
}
