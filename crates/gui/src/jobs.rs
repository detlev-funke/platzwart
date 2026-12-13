//! The operations that run in the background – deleting, copying,
//! moving, packing, extracting, a search through contents: one entry in
//! the status bar (the oldest, with how many more), and a dialog that
//! lists them all; each is paused, resumed and cancelled there.
//!
//! Copying and moving on Windows is Explorer's: its own window has those
//! buttons, so here it is only listed.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use platzwart_archive::Progress as ArchiveProgress;
use platzwart_core::format;
use platzwart_shell::{Control, FileOp};

use crate::zoom;

/// What steers an operation.
pub enum Steer {
    /// Deleting, copying and moving, a search through contents.
    Files(Arc<Control>),
    /// Packing and extracting.
    Archive(Arc<ArchiveProgress>),
}

impl Steer {
    pub fn pause(&self) {
        match self {
            Steer::Files(control) => control.pause(),
            Steer::Archive(progress) => progress.pause(),
        }
    }

    pub fn resume(&self) {
        match self {
            Steer::Files(control) => control.resume(),
            Steer::Archive(progress) => progress.resume(),
        }
    }

    pub fn cancel(&self) {
        match self {
            Steer::Files(control) => control.cancel(),
            Steer::Archive(progress) => progress.cancel(),
        }
    }

    pub fn is_paused(&self) -> bool {
        match self {
            Steer::Files(control) => control.is_paused(),
            Steer::Archive(progress) => progress.is_paused(),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        match self {
            Steer::Files(control) => control.is_cancelled(),
            Steer::Archive(progress) => progress.is_cancelled(),
        }
    }

    /// How far, 0.0 to 1.0, where it is known.
    pub fn fraction(&self) -> Option<f32> {
        match self {
            Steer::Files(control) => control.fraction(),
            Steer::Archive(progress) => {
                let total = progress.total_bytes();
                (total > 0).then(|| (progress.bytes_done() as f64 / total as f64).clamp(0.0, 1.0) as f32)
            }
        }
    }
}

/// What an operation does.
pub enum Work {
    /// Packing into this archive.
    Pack(PathBuf),
    /// Extracting this archive.
    Extract(PathBuf),
    /// Testing this archive (reading it through, writing nothing).
    Test(PathBuf),
    /// Deleting so many entries – for good, or to the Recycle Bin.
    Delete { count: usize, erase: bool },
    /// Copying or moving so many entries there.
    Transfer { op: FileOp, count: usize, dest: String },
    /// Fetching Platzwart of this version and putting it in place.
    Update(platzwart_update::Version),
}

/// A running operation.
pub struct Job {
    pub id: u64,
    pub work: Work,
    /// `None`: Explorer's window steers it.
    pub steer: Option<Steer>,
    pub _task: Option<Task<()>>,
}

impl Job {
    /// What it does, and how far it is where that is told in words.
    pub fn text(&self) -> String {
        let archive = match &self.steer {
            Some(Steer::Archive(progress)) => Some(progress),
            _ => None,
        };
        let name = |path: &PathBuf| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match (&self.work, archive) {
            (Work::Extract(archive), Some(p)) => tr!(
                "Extracting {name}: {percent}%",
                name = name(archive),
                percent = (p.bytes_done() * 100 / p.total_bytes().max(1)).min(99)
            ),
            (Work::Pack(output), Some(p)) => trn!(
                p.total_files(),
                "Compressing {name}: {percent}% ({done} / {n} file)",
                "Compressing {name}: {percent}% ({done} / {n} files)",
                name = name(output),
                percent = p.bytes_done() * 100 / p.total_bytes().max(1),
                done = format::count(p.files_done()),
            ),
            (Work::Extract(archive), None) => tr!("Extracting {name}: {percent}%", name = name(archive), percent = 0),
            (Work::Test(archive), Some(p)) => {
                tr!("Testing {name}: {percent}%", name = name(archive), percent = (p.bytes_done() * 100 / p.total_bytes().max(1)).min(99))
            }
            (Work::Test(archive), None) => tr!("Testing {name}: {percent}%", name = name(archive), percent = 0),
            (Work::Pack(output), None) => trn!(0, "Compressing {name}: {percent}% ({done} / {n} file)", "Compressing {name}: {percent}% ({done} / {n} files)", name = name(output), percent = 0, done = 0),
            (Work::Delete { count, erase: true }, _) => trn!(*count, "Deleting {n} item for good", "Deleting {n} items for good"),
            (Work::Delete { count, .. }, _) if cfg!(windows) => trn!(*count, "Moving {n} item to the Recycle Bin", "Moving {n} items to the Recycle Bin"),
            (Work::Delete { count, .. }, _) => trn!(*count, "Moving {n} item to the Trash", "Moving {n} items to the Trash"),
            (Work::Transfer { op: FileOp::Move, count, dest }, _) => trn!(*count, "Moving {n} item to {dest} …", "Moving {n} items to {dest} …", dest = dest),
            (Work::Transfer { count, dest, .. }, _) => trn!(*count, "Copying {n} item to {dest} …", "Copying {n} items to {dest} …", dest = dest),
            (Work::Update(version), _) => tr!("Updating Platzwart to {version} …", version = version),
        }
    }
}

/// Which operation a button means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKey {
    Job(u64),
    /// The search through contents.
    Search,
}

/// What a button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Pause,
    Resume,
    Cancel,
}

/// An operation as shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: JobKey,
    pub text: String,
    pub fraction: Option<f32>,
    pub paused: bool,
    /// Cancelled: it ends at its next stop.
    pub cancelled: bool,
    /// Pause and cancel are here (else in Explorer's window).
    pub steerable: bool,
}

impl Row {
    pub fn of(job: &Job) -> Row {
        let steer = job.steer.as_ref();
        Row {
            key: JobKey::Job(job.id),
            text: job.text(),
            fraction: steer.and_then(Steer::fraction),
            paused: steer.is_some_and(Steer::is_paused),
            cancelled: steer.is_some_and(Steer::is_cancelled),
            steerable: steer.is_some(),
        }
    }

    /// The search through contents: files read of how many.
    pub fn search(control: &Control, (done, total): (u64, usize)) -> Row {
        Row {
            key: JobKey::Search,
            text: tr!("Searching contents: {done} / {total} files", done = format::count(done), total = format::count(total as u64)),
            fraction: (total > 0).then(|| (done as f64 / total as f64).clamp(0.0, 1.0) as f32),
            paused: control.is_paused(),
            cancelled: control.is_cancelled(),
            steerable: true,
        }
    }

    /// The text, and that it waits or ends.
    pub fn shown(&self) -> String {
        match (self.cancelled, self.paused) {
            (true, _) => format!("{} – {}", self.text, tr!("cancelled")),
            (false, true) => format!("{} – {}", self.text, tr!("paused")),
            (false, false) => self.text.clone(),
        }
    }
}

/// `key` as part of an element id; `place`: where it is drawn (the
/// status bar, the dialog).
fn id_of(place: &str, key: JobKey) -> SharedString {
    match key {
        JobKey::Job(id) => format!("{place}-job-{id}").into(),
        JobKey::Search => format!("{place}-job-search").into(),
    }
}

/// The bar of how far it is (empty where that is not known); greyed while
/// it waits.
fn bar(row: &Row, width: impl Into<Length> + Clone, cx: &App) -> Div {
    let theme = cx.theme();
    let fill = if row.paused { theme.muted_foreground } else { theme.primary };
    div()
        .flex_shrink_0()
        .w(width)
        .h(px(6.))
        .rounded_sm()
        .bg(theme.muted)
        .child(div().h_full().rounded_sm().bg(fill).w(relative(row.fraction.unwrap_or(0.0))))
}

/// Pause or resume, and cancel – for an operation steered here; else the
/// note that Explorer's window has them; none once it is cancelled.
/// `steer` is called with the button's action.
fn buttons(place: &str, row: &Row, steer: impl Fn(Action, &mut Window, &mut App) + Clone + 'static, cx: &App) -> AnyElement {
    if row.cancelled || !row.steerable {
        let note = if row.cancelled { "" } else { tr!("Pause and cancel in Explorer's window") };
        return div().flex_shrink_0().text_xs().text_color(cx.theme().muted_foreground).child(note).into_any_element();
    }
    let id = id_of(place, row.key);
    let (icon, tooltip, action) =
        if row.paused { (IconName::Play, tr!("Resume"), Action::Resume) } else { (IconName::Pause, tr!("Pause"), Action::Pause) };
    let on = |action: Action| {
        let steer = steer.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            steer(action, window, cx);
        }
    };
    h_flex()
        .flex_shrink_0()
        .gap_1()
        .child(
            div().debug_selector({
                let id = id.clone();
                move || format!("{id}-pause")
            })
            .child(Button::new(SharedString::from(format!("{id}-pause"))).xsmall().ghost().icon(Icon::new(icon)).tooltip(tooltip).on_click(on(action))),
        )
        .child(
            div().debug_selector({
                let id = id.clone();
                move || format!("{id}-cancel")
            })
            .child(Button::new(SharedString::from(format!("{id}-cancel"))).xsmall().ghost().icon(Icon::new(IconName::X)).tooltip(tr!("Cancel")).on_click(on(Action::Cancel))),
        )
        .into_any_element()
}

/// The entry in the status bar: the oldest operation – a click on it
/// opens the list of all (`open`) – with its buttons.
pub fn status_entry(
    row: &Row,
    more: usize,
    open: impl Fn(&mut Window, &mut App) + 'static,
    steer: impl Fn(Action, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .flex_shrink_0()
        .gap_2()
        .text_color(theme.foreground)
        .child(
            h_flex()
                .id("jobs")
                .debug_selector(|| "jobs".into())
                .gap_2()
                .cursor_pointer()
                .child(bar(row, zoom::scaled(160., cx), cx))
                .child(row.shown())
                .when(more > 0, |this| this.child(div().text_color(theme.muted_foreground).child(format!("+{more}"))))
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr!("Click to show all running operations")).build(window, cx))
                .on_click(move |_, window, cx| open(window, cx)),
        )
        .child(buttons("status", row, steer, cx))
        .into_any_element()
}

/// The dialog's list: each operation with its bar and buttons, one below
/// the other – or that nothing runs.
pub fn list(rows: &[Row], steer: impl Fn(JobKey, Action, &mut Window, &mut App) + Clone + 'static, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    if rows.is_empty() {
        return v_flex().text_sm().text_color(muted).child(tr!("Nothing is running."));
    }
    v_flex().gap_3().text_sm().children(rows.iter().map(|row| {
        let key = row.key;
        let steer = steer.clone();
        h_flex()
            .debug_selector({
                let id = id_of("dialog", key);
                move || format!("{id}-row")
            })
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap_1()
                    .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(row.shown()))
                    .child(bar(row, relative(1.), cx)),
            )
            .child(buttons("dialog", row, move |action, window, cx| steer(key, action, window, cx), cx))
    }))
}
