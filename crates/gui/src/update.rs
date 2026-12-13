//! Updates, offered in the settings card (see `app::updating`). When the
//! card opens, GitHub is asked whether a newer release is out – once per
//! run, in the background, never holding up the card: a check that failed
//! (offline, GitHub's limit of 60 requests an hour) is passed over in
//! silence and tried again on an opening a quarter of an hour later; one
//! that succeeded only after half a day (Platzwart left running). All
//! windows share what was found: this is the app's, not a window's.
//!
//! Fetching and putting the new Platzwart in place is `platzwart_update`'s
//! (checked against size and SHA-256, the program running replaced or the
//! package handed to the system); it runs as an operation of the window it
//! was started in, paused and cancelled like copying. Effective from the
//! next start – "Restart now" offers it at once.
//!
//! The check can be switched off (`updates.txt`: `aus`). Tests never ask
//! GitHub: they set [`Hooks`].

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::*;
use platzwart_core::settings;
use platzwart_shell::Control;
use platzwart_update::{Endpoint, Error, Plan, Release, Version};

/// The setting: off when the file says so.
const FILE: &str = "updates.txt";
/// A check that failed is tried again on an opening after this …
const RETRY: Duration = Duration::from_secs(15 * 60);
/// … one that succeeded, after this.
const RECHECK: Duration = Duration::from_secs(12 * 3600);

/// What is known of updates.
#[derive(Clone)]
pub enum State {
    /// Nothing yet: not asked, or asking failed – passed over.
    Unknown,
    /// This is the latest release.
    Current,
    /// A newer one is out; what installing it takes here.
    Newer { release: Arc<Release>, plan: Plan },
    /// It is being fetched (and put in place).
    Fetching { release: Arc<Release>, plan: Plan, control: Arc<Control> },
    /// In place: Platzwart starts with it next time.
    Installed(Version),
    /// The package for the system to install, fetched to `file` and
    /// handed to it.
    Fetched { file: PathBuf },
    /// Fetching or putting it in place failed: why.
    Failed { release: Arc<Release>, plan: Plan, error: String },
}

/// What fetching and putting in place came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Done {
    Installed,
    Fetched(PathBuf),
}

/// The check: the newer release and what installing it takes here.
pub type Check = Arc<dyn Fn() -> Result<Option<(Release, Plan)>, Error> + Send + Sync>;
/// Fetching and putting in place, steered by the control.
pub type Work = Arc<dyn Fn(&Release, &Plan, &Control) -> Result<Done, Error> + Send + Sync>;

/// Instead of GitHub: what the tests set.
#[derive(Clone)]
pub struct Hooks {
    pub check: Check,
    pub work: Work,
}

impl Global for Hooks {}

struct Updates {
    state: State,
    /// A check runs.
    checking: bool,
    /// When the last check started; whether it succeeded.
    asked: Option<(Instant, bool)>,
    enabled: bool,
}

impl Global for Updates {}

fn updates(cx: &mut App) -> &mut Updates {
    if !cx.has_global::<Updates>() {
        let enabled = settings::read(FILE).is_none_or(|text| text.trim() != "aus");
        cx.set_global(Updates { state: State::Unknown, checking: false, asked: None, enabled });
    }
    cx.global_mut::<Updates>()
}

/// What is known now.
pub fn state(cx: &mut App) -> State {
    updates(cx).state.clone()
}

/// Whether the check runs when the card opens.
pub fn enabled(cx: &mut App) -> bool {
    updates(cx).enabled
}

/// Switches the check on or off, and remembers it; switched on, it asks
/// at once.
pub fn set_enabled(on: bool, cx: &mut App) {
    updates(cx).enabled = on;
    let _ = settings::write(FILE, if on { "an\n" } else { "aus\n" });
    if on {
        opened(cx);
    }
}

/// Whether a check is due: none runs, nothing is under way, and the last
/// one is long enough ago.
fn due(state: &State, checking: bool, asked: Option<(Instant, bool)>, now: Instant) -> bool {
    let busy = matches!(state, State::Fetching { .. } | State::Installed(_) | State::Fetched { .. });
    !checking && !busy && asked.is_none_or(|(at, ok)| now.duration_since(at) >= if ok { RECHECK } else { RETRY })
}

/// The settings card opened: asks GitHub if that is due.
pub fn opened(cx: &mut App) {
    let updates = updates(cx);
    if !updates.enabled || !due(&updates.state, updates.checking, updates.asked, Instant::now()) {
        return;
    }
    updates.checking = true;
    updates.asked = Some((Instant::now(), false));
    let check = match cx.try_global::<Hooks>() {
        Some(hooks) => hooks.check.clone(),
        None if cfg!(test) => Arc::new(|| Err(Error::Network("tests never ask GitHub".into()))),
        None => Arc::new(check_github),
    };
    let asked = cx.background_spawn(async move { check() });
    cx.spawn(async move |cx| {
        let outcome = asked.await;
        cx.update(|cx| checked(outcome, cx));
    })
    .detach();
}

/// The check's outcome. A failure changes nothing that was known.
fn checked(outcome: Result<Option<(Release, Plan)>, Error>, cx: &mut App) {
    let updates = updates(cx);
    updates.checking = false;
    let Ok(found) = outcome else { return };
    if let Some((at, _)) = updates.asked {
        updates.asked = Some((at, true));
    }
    // Fetching started meanwhile, from what was found before: that goes on.
    if matches!(updates.state, State::Unknown | State::Current | State::Newer { .. } | State::Failed { .. }) {
        updates.state = match found {
            Some((release, plan)) => State::Newer { release: Arc::new(release), plan },
            None => State::Current,
        };
    }
    cx.refresh_windows();
}

/// GitHub asked, and where this Platzwart is looked at.
fn check_github() -> Result<Option<(Release, Plan)>, Error> {
    let Some(release) = platzwart_update::check(&Endpoint::github(), Version::current())? else { return Ok(None) };
    let downloads = platzwart_core::browse::known_folders().into_iter().find(|(name, _)| name == "Downloads").map(|(_, path)| path);
    let plan = match program() {
        Some(exe) => platzwart_update::plan(&exe, downloads.as_deref()),
        None => Plan::PageOnly(platzwart_update::Why::NoPackage),
    };
    Ok(Some((release, plan)))
}

/// Fetching started: of which version, steered by what, ending with what.
pub type Started = (Version, Arc<Control>, Task<Result<Done, Error>>);

/// Starts fetching and putting in place what was found; the task ends
/// with the outcome (see [`finished`]). `None` if there is nothing to.
pub fn start(cx: &mut App) -> Option<Started> {
    let (release, plan) = match &updates(cx).state {
        State::Newer { release, plan } | State::Failed { release, plan, .. } if !matches!(plan, Plan::PageOnly(_)) => (release.clone(), plan.clone()),
        _ => return None,
    };
    let control = Arc::new(Control::new());
    let version = release.version;
    updates(cx).state = State::Fetching { release: release.clone(), plan: plan.clone(), control: control.clone() };
    let work = match cx.try_global::<Hooks>() {
        Some(hooks) => hooks.work.clone(),
        None if cfg!(test) => Arc::new(|_: &Release, _: &Plan, _: &Control| Err(Error::Network("tests never ask GitHub".into()))),
        None => Arc::new(fetch_and_install),
    };
    let steering = control.clone();
    let task = cx.background_spawn(async move { work(&release, &plan, &steering) });
    cx.refresh_windows();
    Some((version, control, task))
}

/// From GitHub, into place.
fn fetch_and_install(release: &Release, plan: &Plan, control: &Control) -> Result<Done, Error> {
    let mut step = |done, total| {
        control.set_progress(done, total);
        control.stop_here()
    };
    match plan {
        Plan::Replace { package, target } => {
            let file = platzwart_update::download(&Endpoint::github(), release, *package, &platzwart_update::folder(), &mut step)?;
            let installed = platzwart_update::install(&file, *package, target);
            let _ = std::fs::remove_file(&file);
            installed.map(|()| Done::Installed)
        }
        Plan::Fetch { package, folder } => platzwart_update::download(&Endpoint::github(), release, *package, folder, &mut step).map(Done::Fetched),
        Plan::PageOnly(_) => Err(Error::Invalid("nothing to install here".into())),
    }
}

/// Fetching ended: what comes of it. Cancelled, the offer stands as
/// before.
pub fn finished(outcome: &Result<Done, Error>, cx: &mut App) {
    let updates = updates(cx);
    let State::Fetching { release, plan, .. } = &updates.state else { return };
    let (release, plan) = (release.clone(), plan.clone());
    let version = release.version;
    updates.state = match outcome {
        Ok(Done::Installed) => State::Installed(version),
        Ok(Done::Fetched(file)) => State::Fetched { file: file.clone() },
        Err(Error::Cancelled) => State::Newer { release, plan },
        Err(err) => State::Failed { release, plan, error: describe(err) },
    };
    cx.refresh_windows();
}

/// An error in the words of the settings card.
pub fn describe(err: &Error) -> String {
    match err {
        Error::Network(_) | Error::RateLimited | Error::Status(_) => tr!("no connection to GitHub").to_string(),
        Error::Mismatch(_) => tr!("the download does not match its checksum").to_string(),
        Error::Missing(_) => tr!("the release has no package for this system").to_string(),
        Error::Cancelled => tr!("cancelled").to_string(),
        Error::Io(err) => err.to_string(),
        Error::Invalid(why) | Error::Tool(why) => why.clone(),
    }
}

/// The program as it was at the start. On Linux a program replaced shows
/// as "… (deleted)" afterwards, so the place is taken while it holds.
static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Notes where the program runs from (at the start).
pub fn remember_program() {
    PROGRAM.get_or_init(|| std::env::current_exe().ok());
}

/// Where the program runs from – where a restart starts it from.
pub fn program() -> Option<PathBuf> {
    PROGRAM.get_or_init(|| std::env::current_exe().ok()).clone()
}

/// What an update left behind (the program put aside, old downloads):
/// away, on a thread of its own – it may wait for a Platzwart restarted
/// to end.
pub fn clean_up() {
    let Some(exe) = program() else { return };
    let _ = std::thread::Builder::new().name("update-clean-up".into()).spawn(move || platzwart_update::clean_up(&exe, &platzwart_update::folder()));
}

/// Starts this Platzwart anew – the one in place now – and ends this one.
/// (Tests start nothing: see `tests::RESTARTS`.)
pub fn restart(cx: &mut App) {
    #[cfg(test)]
    {
        let _ = cx;
        tests::RESTARTS.with(|n| n.set(n.get() + 1));
    }
    #[cfg(not(test))]
    if let Some(exe) = program()
        && std::process::Command::new(exe).arg(crate::single_instance::RESTARTED).spawn().is_ok()
    {
        cx.quit();
    }
}

/// The page of the release, with what it brings.
pub fn open_page(version: Version, cx: &mut App) {
    cx.open_url(&Endpoint::page(version));
}

#[cfg(test)]
pub(crate) mod tests {
    // Not `super::*`: gpui_kit::* has a `test` macro of its own.
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui_kit::App;
    use platzwart_shell::Control;
    use platzwart_update::{Error, Plan, Release, Version};

    use super::{Done, Hooks, State, due};

    thread_local! {
        /// How often "Restart now" would have restarted.
        pub static RESTARTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// A test's checks and work, counted.
    pub fn hooks(check: impl Fn() -> Result<Option<(Release, Plan)>, Error> + Send + Sync + 'static, work: impl Fn(&Release, &Plan, &Control) -> Result<Done, Error> + Send + Sync + 'static, cx: &mut App) {
        cx.set_global(Hooks { check: Arc::new(check), work: Arc::new(work) });
    }

    #[test]
    fn when_a_check_is_due() {
        let now = Instant::now() + Duration::from_secs(48 * 3600);
        let ago = |seconds: u64| now - Duration::from_secs(seconds);
        assert!(due(&State::Unknown, false, None, now), "never asked");
        assert!(!due(&State::Unknown, true, None, now), "one runs");
        assert!(!due(&State::Unknown, false, Some((ago(60), false)), now), "failed a minute ago");
        assert!(due(&State::Unknown, false, Some((ago(15 * 60), false)), now), "failed a quarter of an hour ago");
        assert!(!due(&State::Current, false, Some((ago(3600), true)), now), "succeeded an hour ago");
        assert!(due(&State::Current, false, Some((ago(12 * 3600), true)), now), "half a day ago");
        let control = Arc::new(Control::new());
        let version = Version::parse("2026.1213.1030").unwrap();
        let release = Arc::new(Release { version, assets: Vec::new() });
        let plan = Plan::PageOnly(platzwart_update::Why::Build);
        for busy in [State::Fetching { release, plan, control }, State::Installed(version), State::Fetched { file: PathBuf::from("x.deb") }] {
            assert!(!due(&busy, false, None, now), "nothing asked while an update is under way or done");
        }
    }
}
