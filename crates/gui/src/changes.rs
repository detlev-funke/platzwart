//! What changed on disk lately, as the windows show it: the column
//! "Recently changed" beside the recent folders in the folder tree, and the
//! Changes panel (see `changes_panel`). The [`Activity`] counting it is the
//! index's, one per process (see `Index::activity`); its options are the
//! same for all windows and remembered.

use std::sync::Arc;

use gpui_kit::{App, Global};
use platzwart_core::activity::{self, Activity, Filter, SystemPlaces};
use platzwart_core::search::Exclusions;
use platzwart_core::settings;

/// How the changes are filtered and shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// System files are left out of the Changes panel too (see
    /// [`SystemPlaces`]); among the files changed last they never show.
    pub system: bool,
    /// The own filter applies (the exclusions edited in the Changes panel).
    pub own: bool,
    /// The changes per second are shown beside "Recently changed".
    pub rate: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { system: true, own: false, rate: false }
    }
}

const FILE: &str = "aenderungen.txt";

impl Options {
    fn load() -> Self {
        settings::read(FILE).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    /// `systemdateien=ja|nein`, `eigener-filter=…`, `rate=…`; what is
    /// missing stays as by default. The German words are the file format.
    fn parse(text: &str) -> Self {
        let mut options = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let on = value.trim() == "ja";
            match key.trim() {
                "systemdateien" => options.system = on,
                "eigener-filter" => options.own = on,
                "rate" => options.rate = on,
                _ => {}
            }
        }
        options
    }

    fn text(&self) -> String {
        let word = |on: bool| if on { "ja" } else { "nein" };
        format!("systemdateien={}\neigener-filter={}\nrate={}\n", word(self.system), word(self.own), word(self.rate))
    }
}

/// The options and the own exclusions, for the process.
struct Held {
    options: Options,
    own: Exclusions,
    places: Arc<SystemPlaces>,
    /// The activity filtered (the index's).
    activity: Option<activity::Shared>,
}

impl Global for Held {}

fn held(cx: &mut App) -> &mut Held {
    if cx.try_global::<Held>().is_none() {
        let held = Held { options: Options::load(), own: Exclusions::default(), places: Arc::new(SystemPlaces::here()), activity: None };
        cx.set_global(held);
    }
    cx.global_mut::<Held>()
}

/// Reads the options and filters `activity` as they say (at startup).
pub fn init(activity: activity::Shared, cx: &mut App) {
    held(cx).activity = Some(activity);
    apply(cx);
}

/// The options as they are (as by default before [`init`]).
pub fn options(cx: &App) -> Options {
    cx.try_global::<Held>().map(|held| held.options).unwrap_or_default()
}

/// Takes `options` (remembered), filters the activity so and draws the
/// windows again.
pub fn set_options(options: Options, cx: &mut App) {
    let held = held(cx);
    if held.options != options {
        held.options = options;
        let _ = settings::write(FILE, &options.text());
    }
    apply(cx);
    cx.refresh_windows();
}

/// The own filter's exclusions changed (in a Changes panel).
pub fn set_own(exclusions: Exclusions, cx: &mut App) {
    held(cx).own = exclusions;
    apply(cx);
}

/// Other places as the system's (tests: their folders lie in the
/// temporary folder, which is the system's).
#[cfg(test)]
pub fn set_places(places: SystemPlaces, cx: &mut App) {
    held(cx).places = Arc::new(places);
    apply(cx);
}

/// What the activity leaves out, as the options say.
pub fn filter(cx: &mut App) -> Filter {
    let held = held(cx);
    Filter {
        system: Some(held.places.clone()),
        log_system: !held.options.system,
        own: (held.options.own && !held.own.is_empty()).then(|| held.own.matcher()),
    }
}

/// Filters the activity as the options say.
fn apply(cx: &mut App) {
    let filter = filter(cx);
    if let Some(activity) = &held(cx).activity {
        Activity::lock(activity).set_filter(filter);
    }
}

/// Changes per second as shown: whole numbers from ten on.
pub fn rate_text(rate: f64) -> String {
    if rate >= 10.0 || rate == 0.0 {
        format!("{} /s", rate.round() as u64)
    } else {
        format!("{} /s", platzwart_core::format::fixed(rate, 1))
    }
}

#[cfg(test)]
mod tests {
    use super::Options;

    /// Remembered as written; what is missing is as by default (system
    /// files left out).
    #[test]
    fn remembered() {
        let options = Options { system: false, own: true, rate: true };
        assert_eq!(Options::parse(&options.text()), options);
        assert_eq!(Options::parse(""), Options::default());
        assert!(Options::default().system && !Options::default().own && !Options::default().rate);
        assert_eq!(Options::parse("rate=ja\n"), Options { rate: true, ..Options::default() });
    }

    #[test]
    fn rate_as_shown() {
        assert_eq!(super::rate_text(0.0), "0 /s");
        assert_eq!(super::rate_text(37.4), "37 /s");
        assert!(super::rate_text(2.5).starts_with('2') && super::rate_text(2.5).ends_with("5 /s"), "{}", super::rate_text(2.5));
    }
}

#[cfg(test)]
mod filter_tests {
    use std::time::{Instant, SystemTime};

    use gpui_kit::TestAppContext;
    use platzwart_core::activity::{Activity, Filter, Heard, Kind};
    use platzwart_core::search::{ExclusionKind, Exclusions};

    use super::{Options, init, options, set_options, set_own};

    /// The options filter the activity: system files (the temporary folder
    /// is one) never show among the files changed last; in the log (the
    /// Changes panel) only once they are let in there. The own filter
    /// leaves out what its exclusions say – only while it is on.
    #[gpui_kit::test]
    fn the_options_filter_the_activity(cx: &mut TestAppContext) {
        let activity = Activity::shared(Filter::default());
        cx.update(|cx| init(activity.clone(), cx));
        Activity::lock(&activity).open_log(SystemTime::now());
        let temp = std::env::temp_dir().join("platzwart-system.txt");
        let take = |path: &std::path::Path| {
            let heard = Heard::File { path: path.to_path_buf(), kind: Kind::Modified, size: 1 };
            Activity::lock(&activity).take(&[heard], Instant::now(), SystemTime::now());
        };
        let recent = || Activity::lock(&activity).recent(8).into_iter().map(|r| r.path).collect::<Vec<_>>();
        let logged = || Activity::lock(&activity).log().into_iter().map(|(path, _)| path).collect::<Vec<_>>();
        let none = Vec::<std::path::PathBuf>::new();
        take(&temp);
        assert_eq!(recent(), none, "a system file: not among the files changed last");
        assert_eq!(logged(), none, "nor in the log, at first");
        cx.update(|cx| set_options(Options { system: false, ..options(cx) }, cx));
        take(&temp);
        assert_eq!(recent(), none, "never among the files changed last");
        assert_eq!(logged(), std::slice::from_ref(&temp), "in the log once let in");
        cx.update(|cx| set_options(Options { system: true, ..options(cx) }, cx));
        assert_eq!(logged(), none, "left out again: it goes");

        let root = if cfg!(windows) { std::path::PathBuf::from(r"C:\Daten") } else { std::path::PathBuf::from("/daten") };
        let (log, txt) = (root.join("bericht.log"), root.join("bericht.txt"));
        let mut own = Exclusions::default();
        own.add(ExclusionKind::Extension, "log".into());
        cx.update(|cx| {
            set_options(Options { system: false, ..options(cx) }, cx);
            set_own(own, cx);
        });
        take(&log);
        assert_eq!(recent(), std::slice::from_ref(&log), "the own filter off: it does not leave out");
        cx.update(|cx| set_options(Options { own: true, ..options(cx) }, cx));
        assert_eq!(recent(), Vec::<std::path::PathBuf>::new());
        take(&log);
        take(&txt);
        assert_eq!(recent(), std::slice::from_ref(&txt), "*.log left out");
    }
}
