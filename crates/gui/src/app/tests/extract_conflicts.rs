//! Extracting right into a folder where files of the archive are in the way
//! of files that are there (see `crate::extract_conflicts`): a dialog lists
//! them and asks, and each answer does what it says. The whole app in a
//! window never shown, on folders of their own under %TEMP%.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::drop_menu::{app_on_made, drawn, zip_of};
use super::own_change::{tick, until};
use crate::app::Platzwart;
use crate::extract_conflicts::{self, ConflictTable};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::table::{TableDelegate as _, TableState};
use gpui_kit::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};

/// "p.zip" with a.txt, b.txt, c.txt and d.txt; "q.zip" with an a.txt of
/// its own.
fn archives(root: &Path) {
    zip_of(&root.join("p.zip"), &[("a.txt", "neu a"), ("b.txt", "neu b"), ("c.txt", "neu c"), ("d.txt", "neu d")]);
    zip_of(&root.join("q.zip"), &[("a.txt", "q a")]);
}

/// The folder `name` in `root`, where a.txt and b.txt are already (from a
/// day ago) and c.txt is a folder.
fn in_the_way(root: &Path, name: &str) {
    let dest = root.join(name);
    fs::create_dir_all(dest.join("c.txt")).unwrap();
    for (file, text) in [("a.txt", "alt a"), ("b.txt", "alt b")] {
        fs::write(dest.join(file), text).unwrap();
        let a_day_ago = SystemTime::now() - Duration::from_secs(86_400);
        fs::File::options().write(true).open(dest.join(file)).unwrap().set_modified(a_day_ago).unwrap();
    }
}

fn dialog_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

/// "Extract here" with `archives` into `dest`: the dialog's table.
fn extract_here(app: &Entity<Platzwart>, cx: &mut VisualTestContext, archives: Vec<PathBuf>, dest: &Path) -> Entity<TableState<ConflictTable>> {
    let dest = dest.to_path_buf();
    app.update_in(cx, |app, window, cx| app.extract_into(archives, Some(dest), false, window, cx));
    drawn(cx);
    assert!(dialog_open(cx), "asked first");
    extract_conflicts::shown().expect("the files in the way listed")
}

fn names(table: &Entity<TableState<ConflictTable>>, cx: &mut VisualTestContext) -> Vec<String> {
    table.read_with(cx, |t, _| t.delegate().names())
}

/// What row `row`, column `col` says (0 the box, then name, size, date,
/// what is there, target, archive).
fn cell(table: &Entity<TableState<ConflictTable>>, cx: &mut VisualTestContext, row: usize, col: usize) -> String {
    table.read_with(cx, |t, cx| t.delegate().cell_label(row, col, cx)).map(|s| s.to_string()).unwrap_or_default()
}

fn checked(table: &Entity<TableState<ConflictTable>>, cx: &mut VisualTestContext) -> (usize, usize) {
    table.read_with(cx, |t, _| t.delegate().checked_shown())
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let bounds = cx.debug_bounds(selector.to_string().leak()).unwrap_or_else(|| panic!("{selector} drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    drawn(cx);
}

/// Opens the value filter of column `col` and checks `value` in it.
fn filter(table: &Entity<TableState<ConflictTable>>, cx: &mut VisualTestContext, col: usize, value: &str) {
    let head = cx.debug_bounds(format!("conflict-head-{col}").leak()).expect("the column's title");
    cx.simulate_mouse_down(head.center(), MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(head.center(), MouseButton::Right, Modifiers::none());
    drawn(cx);
    let popup = table.read_with(cx, |t, _| t.delegate().popup().map(|p| p.filter().clone())).expect("the value filter open");
    let row = popup.read_with(cx, |f, cx| f.shown(cx)).iter().position(|(v, _)| v == value).unwrap_or_else(|| panic!("{value} offered"));
    click(cx, &format!("value-filter-row-{row}"));
    // Closed again; the dialog stays.
    cx.simulate_keystrokes("escape");
    drawn(cx);
    assert!(dialog_open(cx));
}

fn read(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap()
}

/// The dialog lists each file in the way – from each archive, by where it
/// goes: a.txt from both, b.txt, and c.txt, where a folder is (no box to
/// check: it stays) – with its size, how what is there compares, the
/// folder it goes to and its archive; not d.txt, whose place is free.
/// Nothing is extracted while it asks. A click on a title sorts, a
/// right-click filters by value; the box in the first title checks all
/// rows shown.
#[gpui_kit::test]
fn the_dialog_lists_the_files_in_the_way(cx: &mut TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "conflicts-list", |root| {
        archives(root);
        in_the_way(root, "Hier");
    });
    let cx = &mut cx;
    let dest = root.join("Hier");
    let table = extract_here(&app, cx, vec![root.join("p.zip"), root.join("q.zip")], &dest);
    assert_eq!(names(&table, cx), ["a.txt", "a.txt", "b.txt", "c.txt"]);
    // Drawn as every table is (see `crate::tables`).
    let top = |cx: &mut VisualTestContext, row: usize| cx.debug_bounds(["conflict-row-0", "conflict-row-1"][row]).expect("row drawn").top();
    let pitch = top(cx, 1) - top(cx, 0);
    cx.update(|window, cx| {
        let text = table.read(cx).delegate().text_size(window);
        crate::tables::assert_drawn_alike("the files in the way", text, pitch, window, cx);
    });
    assert_eq!((cell(&table, cx, 0, 6), cell(&table, cx, 1, 6), cell(&table, cx, 2, 6)), ("p.zip".into(), "q.zip".into(), "p.zip".into()));
    assert_eq!(cell(&table, cx, 0, 5), dest.display().to_string());
    assert_eq!(cell(&table, cx, 2, 2), platzwart_core::format::bytes(5));
    assert!(cell(&table, cx, 2, 4).starts_with(tr!("Older")), "{}", cell(&table, cx, 2, 4));
    assert_eq!(cell(&table, cx, 3, 4), tr!("A folder (stays)"));
    assert!(!dest.join("d.txt").exists(), "nothing extracted while it asks");

    // The box of c.txt cannot be checked; that of b.txt can.
    click(cx, "conflict-check-3");
    assert_eq!(checked(&table, cx), (0, 4));
    // The box in the title checks all that can be – not c.txt –, and once
    // more clears them.
    click(cx, "conflict-check-all");
    assert_eq!(checked(&table, cx), (3, 4));
    click(cx, "conflict-check-all");
    assert_eq!(checked(&table, cx), (0, 4));
    click(cx, "conflict-check-2");
    assert_eq!(checked(&table, cx), (1, 4));
    assert_eq!(cell(&table, cx, 2, 0), tr!("Replace"));

    // By archive, then the other way round.
    click(cx, "conflict-head-6");
    assert_eq!(names(&table, cx), ["a.txt", "b.txt", "c.txt", "a.txt"]);
    click(cx, "conflict-head-6");
    assert_eq!(names(&table, cx), ["a.txt", "c.txt", "b.txt", "a.txt"]);

    // Only what comes from q.zip.
    filter(&table, cx, 6, "q.zip");
    assert_eq!(names(&table, cx), ["a.txt"]);
    assert_eq!(cell(&table, cx, 0, 6), "q.zip");
    assert_eq!(checked(&table, cx), (0, 1), "b.txt checked, but not shown");
    click(cx, "conflict-check-all");
    assert_eq!(checked(&table, cx), (1, 1), "all shown checked");
    let _ = fs::remove_dir_all(&root);
}

/// Each answer does what it says – for the files in the way; what has its
/// place free comes out whatever the answer (but on "Cancel"). A folder
/// in the way always stays. "Extract to" a folder of its own never asks.
#[gpui_kit::test]
fn each_answer_does_what_it_says(cx: &mut TestAppContext) {
    let folders = ["Lassen", "Ersetzen", "Beide", "Gewählt", "Abbrechen"];
    let (app, mut cx, root) = app_on_made(cx, "conflicts-answer", |root| {
        archives(root);
        for name in folders {
            in_the_way(root, name);
        }
    });
    let cx = &mut cx;
    let p = root.join("p.zip");
    let stay: Vec<&str> = folders.iter().copied().chain(["p.zip", "q.zip"]).collect();
    let stay = stay.as_slice();
    let message = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.message.as_ref().map(|m| m.to_string()).unwrap_or_default());

    // "Skip all": what is there stays.
    let dest = root.join("Lassen");
    extract_here(&app, cx, vec![p.clone()], &dest);
    click(cx, "dialog-choice-4");
    assert!(!dialog_open(cx), "answered");
    until(&app, cx, stay, "the rest extracted", |_| dest.join("d.txt").is_file());
    assert_eq!((read(dest.join("a.txt")), read(dest.join("b.txt"))), ("alt a".into(), "alt b".into()));
    assert!(dest.join("c.txt").is_dir() && !dest.join("a (2).txt").exists());

    // "Replace all": written over – not to be undone, only what is new is.
    let dest = root.join("Ersetzen");
    extract_here(&app, cx, vec![p.clone()], &dest);
    click(cx, "dialog-choice-3");
    until(&app, cx, stay, "extracted", |_| dest.join("d.txt").is_file());
    assert_eq!((read(dest.join("a.txt")), read(dest.join("b.txt"))), ("neu a".into(), "neu b".into()));
    assert!(dest.join("c.txt").is_dir(), "a folder stays");
    let replaced = trn!(2, "{n} file replaced", "{n} files replaced");
    assert!(message(cx).contains(&replaced), "{}", message(cx));
    let undo = app.update(cx, |app, _| app.history.pop());
    assert!(matches!(&undo, Some((_, crate::undo::Entry::Created(made))) if *made == [dest.join("d.txt")]), "only what is new to undo");

    // "Keep both": what comes out gets a number.
    let dest = root.join("Beide");
    extract_here(&app, cx, vec![p.clone()], &dest);
    click(cx, "dialog-choice-1");
    until(&app, cx, stay, "extracted", |_| dest.join("d.txt").is_file());
    assert_eq!((read(dest.join("a.txt")), read(dest.join("a (2).txt"))), ("alt a".into(), "neu a".into()));
    assert_eq!((read(dest.join("b.txt")), read(dest.join("b (2).txt"))), ("alt b".into(), "neu b".into()));
    assert!(dest.join("c.txt").is_dir() && !dest.join("c (2).txt").exists(), "a folder stays");

    // "Replace checked": those checked and shown – a.txt is checked, but
    // filtered out.
    let dest = root.join("Gewählt");
    let table = extract_here(&app, cx, vec![p.clone()], &dest);
    assert_eq!(names(&table, cx), ["a.txt", "b.txt", "c.txt"]);
    click(cx, "conflict-check-0");
    click(cx, "conflict-check-1");
    filter(&table, cx, 1, "B");
    assert_eq!(names(&table, cx), ["b.txt"]);
    click(cx, "dialog-choice-2");
    until(&app, cx, stay, "extracted", |_| dest.join("d.txt").is_file());
    assert_eq!((read(dest.join("a.txt")), read(dest.join("b.txt"))), ("alt a".into(), "neu b".into()));

    // "Cancel": nothing at all.
    let dest = root.join("Abbrechen");
    extract_here(&app, cx, vec![p.clone()], &dest);
    click(cx, "dialog-choice-0");
    assert!(!dialog_open(cx));
    for _ in 0..5 {
        tick(cx);
    }
    assert!(!dest.join("d.txt").exists(), "nothing extracted");
    assert_eq!((read(dest.join("a.txt")), read(dest.join("b.txt"))), ("alt a".into(), "alt b".into()));

    // Into a folder of its own: a new one – nothing in the way, no question.
    let dest = root.join("Abbrechen");
    app.update_in(cx, |app, window, cx| app.extract_into(vec![p.clone()], Some(dest.clone()), true, window, cx));
    drawn(cx);
    assert!(!dialog_open(cx), "not asked");
    until(&app, cx, stay, "extracted into its own folder", |_| dest.join("p/a.txt").is_file());
    let _ = fs::remove_dir_all(&root);
}
