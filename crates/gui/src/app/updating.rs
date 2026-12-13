//! The bottom row of the settings card: a newer Platzwart and what comes
//! of fetching it (see `crate::update`). Fetching runs as an operation of
//! this window, in the status bar with its pause and cancel; what comes of
//! it holds for every window.

use super::*;
use crate::jobs::{Job, Steer, Work};
use crate::update::{self, Done, State};
use platzwart_update::{Error, Plan, Version, Why};

impl Platzwart {
    /// The row – none while there is no news (not asked yet, asking
    /// failed, this is the latest).
    pub(super) fn render_update_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let page = |version: Version| {
            tagged("update-page", Button::new("update-page").xsmall().ghost().label(tr!("What's new")).on_click(move |_, _, cx| update::open_page(version, cx)))
        };
        let (line, note, bar, buttons): (String, Option<String>, Option<f32>, Vec<AnyElement>) = match update::state(cx) {
            State::Unknown | State::Current => return None,
            State::Newer { release, plan } => {
                let version = release.version;
                let line = tr!("Update to {version} available", version = version);
                match plan {
                    Plan::Replace { .. } => (line, None, None, vec![page(version), self.install_button(tr!("Install"), None, cx)]),
                    Plan::Fetch { .. } => {
                        let tooltip = tr!("Downloads the package and opens it with the system's software installer");
                        (line, None, None, vec![page(version), self.install_button(tr!("Download"), Some(tooltip), cx)])
                    }
                    Plan::PageOnly(why) => (line, Some(reason(&why)), None, vec![page(version)]),
                }
            }
            State::Fetching { release, control, .. } => {
                (tr!("Updating Platzwart to {version} …", version = release.version), None, Some(control.fraction().unwrap_or(0.0)), Vec::new())
            }
            State::Installed(version) => {
                let busy = !self.job_rows().is_empty();
                let weak = cx.entity().downgrade();
                let restart = Button::new("update-restart").xsmall().primary().label(tr!("Restart now")).disabled(busy).on_click(move |_, _, cx| {
                    // The operations of every window: none may be cut off.
                    let mine = weak.upgrade().is_some_and(|app| !app.read(cx).job_rows().is_empty());
                    if !mine && !operations_elsewhere(cx) {
                        update::restart(cx);
                    } else if let Some(app) = weak.upgrade() {
                        app.update(cx, |app, cx| {
                            app.message = Some(tr!("Restart once the running operations have ended.").into());
                            cx.notify();
                        });
                    }
                });
                let note = busy.then(|| tr!("Restart once the running operations have ended.").to_string());
                (tr!("Platzwart {version} is installed – it takes effect when Platzwart starts again.", version = version), note, None, vec![tagged("update-restart", restart)])
            }
            State::Fetched { file, .. } => {
                let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let open = Button::new("update-open").xsmall().label(tr!("Open")).on_click(move |_, _, cx| crate::shell::open(&file, cx));
                (tr!("{file} downloaded – opening it installs the update.", file = name), None, None, vec![tagged("update-open", open)])
            }
            State::Failed { release, error, .. } => {
                let version = release.version;
                (tr!("Update to {version} failed: {error}", version = version, error = error), None, None, vec![page(version), self.install_button(tr!("Try again"), None, cx)])
            }
        };
        Some(
            v_flex()
                .id("update-row")
                .debug_selector(|| "update-row".into())
                .gap_1()
                .pt_2()
                .border_t_1()
                .border_color(theme.border)
                .text_xs()
                .child(div().text_color(theme.foreground).child(line))
                .children(note.map(|note| div().text_color(theme.muted_foreground).child(note)))
                .children(bar.map(|fraction| {
                    div().h(px(4.)).rounded_sm().bg(theme.muted).child(div().h_full().rounded_sm().bg(theme.primary).w(relative(fraction)))
                }))
                .when(!buttons.is_empty(), |row| row.child(h_flex().justify_end().gap_1().children(buttons)))
                .into_any_element(),
        )
    }

    fn install_button(&self, label: &'static str, tooltip: Option<&'static str>, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("update-install").xsmall().primary().label(label).on_click(cx.listener(|this, _, _, cx| this.start_update(cx)));
        match tooltip {
            Some(tooltip) => tagged("update-install", button.tooltip(tooltip)),
            None => tagged("update-install", button),
        }
    }

    /// Fetches the newer Platzwart and puts it in place – an operation of
    /// this window. What comes of it is the app's, also should the window
    /// close meanwhile.
    pub(super) fn start_update(&mut self, cx: &mut Context<Self>) {
        let Some((version, control, work)) = update::start(cx) else { return };
        let id = self.new_job_id();
        cx.spawn(async move |this, cx| {
            let outcome = work.await;
            cx.update(|cx| update::finished(&outcome, cx));
            this.update(cx, |this, cx| {
                this.end_job(id);
                this.message = Some(match &outcome {
                    Ok(Done::Installed) => tr!("Platzwart {version} is installed – it takes effect when Platzwart starts again.", version = version),
                    Ok(Done::Fetched(file)) => {
                        // To the system's software installer.
                        crate::shell::open(file, cx);
                        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        tr!("{file} downloaded – opening it installs the update.", file = name)
                    }
                    Err(Error::Cancelled) => tr!("Operation cancelled").to_string(),
                    Err(err) => tr!("Update to {version} failed: {error}", version = version, error = update::describe(err)),
                }
                .into());
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.jobs.push(Job { id, work: Work::Update(version), steer: Some(Steer::Files(control)), _task: None });
        cx.notify();
    }
}

/// A button, findable by the tests.
fn tagged(name: &'static str, button: Button) -> AnyElement {
    div().debug_selector(move || name.into()).child(button).into_any_element()
}

/// Why only the release page, in a sentence.
fn reason(why: &Why) -> String {
    match why {
        Why::Build => tr!("This Platzwart is a build of your own: update it by building it anew.").to_string(),
        Why::NoPackage => tr!("The release has no package for this system.").to_string(),
        Why::Locked(folder) => tr!("No permission to write to {folder}: install the update by hand.", folder = folder.display()),
        Why::System => tr!("Installed through the system's package manager: update it there.").to_string(),
        Why::Translocated => tr!("macOS runs Platzwart from a temporary place: move it to the Applications folder first.").to_string(),
    }
}

/// Whether an operation runs in another window (the one in front is busy
/// with the click, and is asked on its own).
fn operations_elsewhere(cx: &App) -> bool {
    cx.windows().into_iter().filter_map(|window| window.downcast::<gpui_kit::base::Root>()).any(|root| {
        root.read(cx)
            .ok()
            .and_then(|root| root.view().clone().downcast::<Platzwart>().ok())
            .is_some_and(|app| !app.read(cx).job_rows().is_empty())
    })
}
