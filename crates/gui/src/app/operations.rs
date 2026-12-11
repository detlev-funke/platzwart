//! The operations running in the background (see [`crate::jobs`]):
//! numbered, ended, shown in the status bar and in their dialog, paused,
//! resumed and cancelled from there.

use super::*;
use crate::jobs::{self, Action, JobKey, Row};

impl Platzwart {
    /// The number of an operation about to start (its task needs it to
    /// end it).
    pub(super) fn new_job_id(&mut self) -> u64 {
        self.next_job += 1;
        self.next_job
    }

    /// The operation is done: it leaves the list.
    pub(super) fn end_job(&mut self, id: u64) {
        self.jobs.retain(|job| job.id != id);
    }

    /// What runs, the oldest first – the search through contents last.
    pub(super) fn job_rows(&self) -> Vec<Row> {
        let mut rows: Vec<Row> = self.jobs.iter().map(Row::of).collect();
        if let Some(contents) = self.search.as_ref().and_then(|search| search.contents.as_ref()) {
            rows.push(Row::search(contents.control(), contents.progress()));
        }
        rows
    }

    /// A button of an operation was pressed.
    pub(super) fn steer_job(&mut self, key: JobKey, action: Action, cx: &mut Context<Self>) {
        match key {
            JobKey::Job(id) => {
                if let Some(steer) = self.jobs.iter().find(|job| job.id == id).and_then(|job| job.steer.as_ref()) {
                    match action {
                        Action::Pause => steer.pause(),
                        Action::Resume => steer.resume(),
                        Action::Cancel => steer.cancel(),
                    }
                }
            }
            JobKey::Search => {
                if let Some(contents) = self.search.as_ref().and_then(|search| search.contents.as_ref()) {
                    let control = contents.control();
                    match action {
                        Action::Pause => control.pause(),
                        Action::Resume => control.resume(),
                        Action::Cancel => control.cancel(),
                    }
                }
            }
        }
        cx.notify();
    }

    /// The status bar's entry: the oldest operation with its buttons, a
    /// click opens the list of all.
    pub(super) fn render_job_entry(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rows = self.job_rows();
        let row = rows.first()?;
        let weak = cx.entity().downgrade();
        let open = {
            let weak = weak.clone();
            move |window: &mut Window, cx: &mut App| {
                weak.update(cx, |this, cx| this.open_jobs_dialog(window, cx)).ok();
            }
        };
        let key = row.key;
        let steer = move |action, _: &mut Window, cx: &mut App| {
            weak.update(cx, |this, cx| this.steer_job(key, action, cx)).ok();
        };
        Some(jobs::status_entry(row, rows.len() - 1, open, steer, cx))
    }

    /// The dialog listing every operation that runs, one below the other,
    /// each with its buttons; it follows them as they go on and end.
    pub(super) fn open_jobs_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let rows = weak.upgrade().map(|app| app.read(cx).job_rows()).unwrap_or_default();
            let weak = weak.clone();
            let steer = move |key, action, _: &mut Window, cx: &mut App| {
                weak.update(cx, |this, cx| this.steer_job(key, action, cx)).ok();
            };
            dialog.title(tr!("Running operations")).w(px(560.)).child(jobs::list(&rows, steer, cx))
        });
    }
}
