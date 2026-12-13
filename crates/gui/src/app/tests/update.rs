//! The update row of the settings card (see `crate::update` and
//! `app::updating`): asked once when the card opens, shown, fetched and
//! put in place, restarted. The whole app in a window never shown; GitHub
//! is never asked – the check and the work are the test's own (`Hooks`),
//! and fetching itself is tested in the update crate against a server on
//! 127.0.0.1.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::drop_menu::{app_on_made, drawn};
use crate::app::Platzwart;
use crate::jobs::{Job, Work};
use crate::update::{self, Done, State};
use gpui_kit::{Entity, Modifiers, VisualTestContext};
use platzwart_update::{Error, Package, Plan, Release, Version, Why};

fn version() -> Version {
    Version::parse("2026.1213.1030").unwrap()
}

fn release() -> Release {
    Release { version: version(), assets: Vec::new() }
}

fn shown(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(selector.to_string().leak()).is_some()
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let bounds = cx.debug_bounds(selector.to_string().leak()).unwrap_or_else(|| panic!("{selector} drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    drawn(cx);
}

/// Opens or closes the settings card, as the gear does.
fn gear(app: &Entity<Platzwart>, cx: &mut VisualTestContext) {
    app.update_in(cx, |app, window, cx| app.toggle_settings(window, cx));
    drawn(cx);
}

fn state(cx: &mut VisualTestContext) -> State {
    cx.update(|_, cx| update::state(cx))
}

/// The checks and the work the app asked for, counted; `plan`: what the
/// check finds, `work`: what fetching comes to.
fn hooked(cx: &mut VisualTestContext, plan: Option<Plan>, work: impl Fn() -> Result<Done, Error> + Send + Sync + 'static) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (checks, works) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (counted_checks, counted_works) = (checks.clone(), works.clone());
    cx.update(|_, cx| {
        update::tests::hooks(
            move || {
                counted_checks.fetch_add(1, Ordering::SeqCst);
                Ok(plan.clone().map(|plan| (release(), plan)))
            },
            move |release, _, control| {
                counted_works.fetch_add(1, Ordering::SeqCst);
                assert_eq!(release.version, version());
                control.set_progress(10, 10);
                work()
            },
            cx,
        )
    });
    (checks, works)
}

fn replace() -> Plan {
    Plan::Replace { package: Package::WindowsZip, target: PathBuf::from("C:\\Programme\\Platzwart\\platzwart.exe") }
}

/// Asked when the card opens – once: closed and opened again it is not
/// asked anew. "Install" fetches it as an operation and puts it in place;
/// "Restart now" restarts.
#[gpui_kit::test]
fn offered_installed_restarted(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, _root) = app_on_made(cx, "update-offer", |_| {});
    let cx = &mut cx;
    let (checks, works) = hooked(cx, Some(replace()), || Ok(Done::Installed));
    assert!(!shown(cx, "update-row"));
    assert_eq!(checks.load(Ordering::SeqCst), 0, "not asked before the card opens");

    gear(&app, cx);
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert!(shown(cx, "update-row") && shown(cx, "update-install") && shown(cx, "update-page"));
    assert!(matches!(state(cx), State::Newer { .. }));
    gear(&app, cx);
    gear(&app, cx);
    assert_eq!(checks.load(Ordering::SeqCst), 1, "asked once per run");

    // What's new: the release's page.
    click(cx, "update-page");
    assert_eq!(cx.opened_url().as_deref(), Some("https://github.com/detlev-funke/platzwart/releases/tag/v2026.1213.1030"));

    click(cx, "update-install");
    assert_eq!(works.load(Ordering::SeqCst), 1);
    assert!(matches!(state(cx), State::Installed(v) if v == version()));
    assert!(app.read_with(cx, |app, _| app.jobs.is_empty()), "the operation ended");
    assert!(shown(cx, "update-restart") && !shown(cx, "update-install"));
    assert!(app.read_with(cx, |app, _| app.message.as_deref().is_some_and(|m| m.contains("2026.1213.1030"))));

    update::tests::RESTARTS.with(|n| n.set(0));
    click(cx, "update-restart");
    assert_eq!(update::tests::RESTARTS.with(|n| n.get()), 1, "restarted");
    gear(&app, cx);
    gear(&app, cx);
    assert_eq!(checks.load(Ordering::SeqCst), 1, "installed: not asked again");
}

/// While an operation runs – in this window or another –, "Restart now"
/// waits: it would cut it off.
#[gpui_kit::test]
fn no_restart_while_operations_run(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "update-busy", |_| {});
    let cx = &mut cx;
    hooked(cx, Some(replace()), || Ok(Done::Installed));
    gear(&app, cx);
    click(cx, "update-install");
    // Another window, deleting.
    let (other, mut other_cx) = super::app_in_window(cx, platzwart_core::scan(&root).unwrap());
    other.update(&mut other_cx, |other, cx| {
        let id = other.new_job_id();
        other.jobs.push(Job { id, work: Work::Delete { count: 2, erase: true }, steer: None, _task: None });
        cx.notify();
    });
    drawn(cx);
    update::tests::RESTARTS.with(|n| n.set(0));
    click(cx, "update-restart");
    assert_eq!(update::tests::RESTARTS.with(|n| n.get()), 0, "not while another window deletes");
    other.update(&mut other_cx, |other, cx| {
        other.jobs.clear();
        cx.notify();
    });
    drawn(cx);
    // This window, deleting.
    app.update(cx, |app, cx| {
        let id = app.new_job_id();
        app.jobs.push(Job { id, work: Work::Delete { count: 1, erase: true }, steer: None, _task: None });
        cx.notify();
    });
    drawn(cx);
    update::tests::RESTARTS.with(|n| n.set(0));
    click(cx, "update-restart");
    assert_eq!(update::tests::RESTARTS.with(|n| n.get()), 0, "not while copying, deleting …");
    app.update(cx, |app, cx| {
        app.jobs.clear();
        cx.notify();
    });
    drawn(cx);
    click(cx, "update-restart");
    assert_eq!(update::tests::RESTARTS.with(|n| n.get()), 1, "once they ended");
}

/// Offline, GitHub's limit: nothing shown, and not asked again at once.
#[gpui_kit::test]
fn failures_pass_in_silence(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, _root) = app_on_made(cx, "update-silent", |_| {});
    let cx = &mut cx;
    let checks = Arc::new(AtomicUsize::new(0));
    let counted = checks.clone();
    cx.update(|_, cx| {
        update::tests::hooks(
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                Err(Error::RateLimited)
            },
            |_, _, _| unreachable!("nothing to fetch"),
            cx,
        )
    });
    gear(&app, cx);
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert!(!shown(cx, "update-row"), "a failed check shows nothing");
    assert!(shown(cx, "update-check"), "the card is there all the same");
    assert!(matches!(state(cx), State::Unknown), "a failure changes nothing that was known");
    gear(&app, cx);
    gear(&app, cx);
    assert_eq!(checks.load(Ordering::SeqCst), 1, "tried again only a quarter of an hour later");
}

/// The latest already: nothing shown either.
#[gpui_kit::test]
fn the_latest_shows_nothing(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, _root) = app_on_made(cx, "update-current", |_| {});
    let cx = &mut cx;
    let (checks, _) = hooked(cx, None, || unreachable!());
    gear(&app, cx);
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert!(matches!(state(cx), State::Current));
    assert!(!shown(cx, "update-row"), "the latest: nothing to say");
}

/// Switched off: opening the card asks nothing; switched on again, it asks
/// at once.
#[gpui_kit::test]
fn switched_off(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, _root) = app_on_made(cx, "update-off", |_| {});
    let cx = &mut cx;
    let (checks, _) = hooked(cx, Some(replace()), || Ok(Done::Installed));
    cx.update(|_, cx| update::set_enabled(false, cx));
    gear(&app, cx);
    assert_eq!(checks.load(Ordering::SeqCst), 0);
    assert!(!shown(cx, "update-row"));
    click(cx, "update-check");
    assert!(cx.update(|_, cx| update::enabled(cx)), "the box switches it on");
    assert_eq!(checks.load(Ordering::SeqCst), 1, "and it asks at once");
    assert!(shown(cx, "update-row"));
}

/// Where Platzwart cannot replace itself: the reason and the release page,
/// no "Install".
#[gpui_kit::test]
fn only_the_page(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, _root) = app_on_made(cx, "update-page", |_| {});
    let cx = &mut cx;
    let (_, works) = hooked(cx, Some(Plan::PageOnly(Why::Locked(PathBuf::from("C:\\Program Files\\Platzwart")))), || Ok(Done::Installed));
    gear(&app, cx);
    assert!(shown(cx, "update-row") && shown(cx, "update-page"));
    assert!(!shown(cx, "update-install"));
    app.update(cx, |app, cx| app.start_update(cx));
    drawn(cx);
    assert_eq!(works.load(Ordering::SeqCst), 0, "nothing fetched for the page alone");
}

/// Failed: the reason, and "Try again"; cancelled: the offer as before.
#[gpui_kit::test]
fn failed_or_cancelled(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, _root) = app_on_made(cx, "update-failed", |_| {});
    let cx = &mut cx;
    let turn = Arc::new(AtomicUsize::new(0));
    let counted = turn.clone();
    hooked(cx, Some(replace()), move || match counted.fetch_add(1, Ordering::SeqCst) {
        0 => Err(Error::Mismatch("checksum".into())),
        1 => Err(Error::Cancelled),
        _ => Ok(Done::Installed),
    });
    gear(&app, cx);
    click(cx, "update-install");
    match state(cx) {
        State::Failed { error, .. } => assert_eq!(error, "the download does not match its checksum"),
        _ => panic!("failed"),
    }
    assert!(shown(cx, "update-install"), "Try again");
    click(cx, "update-install");
    assert!(matches!(state(cx), State::Newer { .. }), "cancelled: offered as before");
    click(cx, "update-install");
    assert!(matches!(state(cx), State::Installed(_)));
}

/// Installed by the system (the .deb): fetched into Downloads and handed
/// to the system's installer.
#[gpui_kit::test]
fn fetched_for_the_system(cx: &mut gpui_kit::TestAppContext) {
    let (app, mut cx, root) = app_on_made(cx, "update-deb", |_| {});
    let cx = &mut cx;
    let file = root.join("Platzwart-2026.1213.1030-linux-x64.deb");
    let fetched = file.clone();
    hooked(cx, Some(Plan::Fetch { package: Package::LinuxDeb, folder: root.clone() }), move || Ok(Done::Fetched(fetched.clone())));
    gear(&app, cx);
    crate::shell::OPENED.with_borrow_mut(|opened| opened.clear());
    click(cx, "update-install");
    assert!(crate::shell::OPENED.with_borrow(|opened| opened.contains(&file)), "handed to the system");
    assert!(matches!(state(cx), State::Fetched { .. }));
    assert!(shown(cx, "update-open"));
}
