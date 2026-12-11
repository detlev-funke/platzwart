//! The operations running in the background (see `crate::jobs`): the
//! status bar's entry, the dialog listing them all, their buttons;
//! deleting as an operation, cancelled; the search through contents
//! cancelled from the dialog. The whole app in a window never shown, each
//! test on a folder of its own under %TEMP%. Nothing goes to the real
//! Recycle Bin (only deleting for good runs) and nothing through
//! Explorer; pausing work on its threads is tested below the window (see
//! `crate::shell` and the shell crate), as gpui's test scheduler runs the
//! background work on the test's own thread.

use std::path::PathBuf;
use std::sync::Arc;

use super::drop_menu::{app_on_made, drawn};
use super::own_change::tick;
use crate::app::{ActiveSearch, Platzwart};
use crate::jobs::{Action, Job, JobKey, Steer, Work};
use gpui_kit::{Entity, Modifiers, VisualTestContext};
use platzwart_core::content_cache::ContentCache;
use platzwart_core::search::{Query, SearchOptions};
use platzwart_shell::{Control, FileOp};

fn click(cx: &mut VisualTestContext, selector: &str) {
    let bounds = cx.debug_bounds(selector.to_string().leak()).unwrap_or_else(|| panic!("{selector} drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    drawn(cx);
}

fn shown(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(selector.to_string().leak()).is_some()
}

/// A made-up operation – no work behind it, steered by `steer`.
fn add_job(app: &Entity<Platzwart>, cx: &mut VisualTestContext, work: Work, steer: Option<Steer>) -> u64 {
    let id = app.update(cx, |app, cx| {
        let id = app.new_job_id();
        app.jobs.push(Job { id, work, steer, _task: None });
        cx.notify();
        id
    });
    drawn(cx);
    id
}

fn texts(app: &Entity<Platzwart>, cx: &mut VisualTestContext) -> Vec<String> {
    app.read_with(cx, |app, _| app.job_rows().iter().map(|row| row.shown()).collect())
}

/// The status bar shows the oldest operation with its buttons, a click on
/// it the dialog with all of them, each with its own buttons; one that
/// Explorer's window steers has none here, one cancelled none any more.
#[gpui_kit::test]
fn entry_dialog_and_buttons(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "jobs-entry", |_| {});
    let cx = &mut cx;
    assert!(!shown(cx, "jobs"), "nothing runs: no entry");

    let control = Arc::new(Control::new());
    let first = add_job(&app, cx, Work::Delete { count: 3, erase: true }, Some(Steer::Files(control.clone())));
    assert!(shown(cx, "jobs"));
    assert_eq!(texts(&app, cx), ["Deleting 3 items for good"]);

    let pause = format!("status-job-{first}-pause");
    click(cx, &pause);
    assert!(control.is_paused(), "paused from the status bar");
    assert_eq!(texts(&app, cx), ["Deleting 3 items for good – paused"]);
    click(cx, &pause);
    assert!(!control.is_paused(), "the same button resumes");
    assert!(!shown(cx, &format!("dialog-job-{first}-row")), "the buttons do not open the dialog");

    click(cx, "jobs");
    assert!(shown(cx, &format!("dialog-job-{first}-row")), "a click on the entry lists the operations");

    // Copying through Explorer: listed, its buttons are in its window.
    let explorer = add_job(&app, cx, Work::Transfer { op: FileOp::Copy, count: 2, dest: "D:\\Ziel".into() }, None);
    let archive = Arc::new(platzwart_archive::Progress::new());
    let packing = add_job(&app, cx, Work::Pack(root.join("paket.zip")), Some(Steer::Archive(archive.clone())));
    for id in [first, explorer, packing] {
        assert!(shown(cx, &format!("dialog-job-{id}-row")), "one below the other: {id}");
    }
    assert!(!shown(cx, &format!("dialog-job-{explorer}-pause")) && !shown(cx, &format!("dialog-job-{explorer}-cancel")));

    click(cx, &format!("dialog-job-{packing}-pause"));
    assert!(archive.is_paused() && !control.is_paused(), "each its own");
    click(cx, &format!("dialog-job-{packing}-pause"));
    assert!(!archive.is_paused());
    click(cx, &format!("dialog-job-{first}-cancel"));
    assert!(control.is_cancelled() && !archive.is_cancelled());
    assert!(!shown(cx, &format!("dialog-job-{first}-pause")), "cancelled: no buttons any more");
    assert_eq!(texts(&app, cx)[0], "Deleting 3 items for good – cancelled");

    // Ended, they leave the list and the status bar.
    app.update(cx, |app, cx| {
        for id in [first, explorer, packing] {
            app.end_job(id);
        }
        cx.notify();
    });
    drawn(cx);
    assert!(!shown(cx, "jobs") && !shown(cx, &format!("dialog-job-{first}-row")));
    std::fs::remove_dir_all(&root).unwrap();
}

/// Deleting for good runs as an operation and ends on its own; cancelled
/// before it starts, everything stays and the message says so.
#[gpui_kit::test]
fn deleting_as_an_operation(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "jobs-delete", |root| {
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(root.join(name), name).unwrap();
        }
    });
    let cx = &mut cx;
    let (a, b, c) = (root.join("a.txt"), root.join("b.txt"), root.join("c.txt"));

    let rows = app.update_in(cx, |app, window, cx| {
        app.delete_paths(vec![a.clone(), b.clone()], true, window, cx);
        app.job_rows()
    });
    assert_eq!(rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(), ["Deleting 2 items for good"]);
    tick(cx);
    assert!(!a.exists() && !b.exists(), "deleted");
    assert!(app.read_with(cx, |app, _| app.jobs.is_empty()), "done, it leaves the list");
    assert_eq!(app.read_with(cx, |app, _| app.message.clone()).as_deref(), Some("2 items deleted for good"));

    app.update_in(cx, |app, window, cx| {
        app.delete_paths(vec![c.clone()], true, window, cx);
        let id = app.jobs[0].id;
        app.steer_job(JobKey::Job(id), Action::Cancel, cx);
    });
    tick(cx);
    assert!(c.exists(), "cancelled before it started: stays");
    assert!(app.read_with(cx, |app, _| app.jobs.is_empty()));
    assert_eq!(app.read_with(cx, |app, _| app.message.clone()).as_deref(), Some("0 items deleted for good · cancelled"));
    std::fs::remove_dir_all(&root).unwrap();
}

/// The search through contents is listed too; cancelled from the dialog,
/// it ends and its summary says so.
#[gpui_kit::test]
fn a_content_search_cancelled(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "jobs-search", |root| {
        for i in 0..20 {
            std::fs::write(root.join(format!("{i}.txt")), "am Montag").unwrap();
        }
    });
    let cx = &mut cx;
    let control = app.update_in(cx, |app, window, cx| {
        let tree = app.tree.clone().unwrap();
        let top = tree.borrow().find_path(&root).unwrap();
        let files = platzwart_core::search::files_below(&tree.borrow(), top, &Default::default());
        let options = SearchOptions { terms: vec!["montag".into()], contents: true, ..Default::default() };
        let query = Query::new(&options).unwrap().unwrap();
        let contents = platzwart_core::search::search_contents(files, &query, Arc::new(ContentCache::new(1 << 20)));
        let control = contents.control().clone();
        app.search = Some(ActiveSearch {
            scope: top,
            hits: Vec::new(),
            contents: Some(contents),
            summary: String::new(),
            from_details: false,
            by_name: None,
            reading: None,
            shown: false,
        });
        app.open_jobs_dialog(window, cx);
        control
    });
    drawn(cx);
    assert!(shown(cx, "dialog-job-search-row"), "listed");
    click(cx, "dialog-job-search-cancel");
    assert!(control.is_cancelled());
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.read_with(cx, |app, _| app.search.as_ref().is_some_and(|s| s.contents.is_some())) {
        assert!(std::time::Instant::now() < until, "the search ends");
        std::thread::sleep(std::time::Duration::from_millis(5));
        tick(cx);
    }
    let summary = app.read_with(cx, |app, _| app.search.as_ref().unwrap().summary.clone());
    assert!(summary.ends_with(" · cancelled"), "{summary}");
    drawn(cx);
    assert!(!shown(cx, "dialog-job-search-row"), "ended: no longer listed");
    std::fs::remove_dir_all(&root).unwrap();
}

/// After a copy or move – stopped part way too – what undo takes back is
/// only what landed: a move once its target is there and its source gone.
#[test]
fn what_landed() {
    let root = std::env::temp_dir().join(format!("platzwart-landed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let at = |name: &str| root.join(name);
    for name in ["moved-to", "half-from", "half-to", "untouched-from", "copied"] {
        std::fs::write(at(name), name).unwrap();
    }
    let moved = vec![
        (at("moved-from"), at("moved-to")),
        (at("half-from"), at("half-to")),
        (at("untouched-from"), at("untouched-to")),
    ];
    let copies: Vec<PathBuf> = vec![at("copied"), at("not-copied")];
    let (moved, copies) = crate::app::commands::landed(moved, copies);
    assert_eq!(moved, [(at("moved-from"), at("moved-to"))]);
    assert_eq!(copies, [at("copied")]);
    std::fs::remove_dir_all(&root).unwrap();
}
