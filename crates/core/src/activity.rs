//! What changed on disk lately, file by file: the files changed last, how
//! many changes come per second and – while someone looks (the Changes
//! panel) – a log of up to [`LOG_KEPT`] files: how often each changed,
//! what happened last, when, and how big it is now.
//!
//! It hears the changes of [`watch`](crate::watch) as they are reported,
//! on the watcher's own thread ([`Activity::tap`]): what has to be asked
//! of the disk – whether something new is a file, its size – is asked
//! there ([`heard`]); the [`Activity`] itself only keeps count, so a
//! window reading it never waits for the disk. A [`Filter`] leaves out
//! the system's files ([`SystemPlaces`]) and what the user's own
//! exclusions name.

use std::collections::{HashMap, VecDeque};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::search::{ExclusionMatcher, Exclusions};
use crate::watch::{Change, Tap};

/// The most files the log keeps: a new one pushes out the one whose last
/// change is the oldest.
pub const LOG_KEPT: usize = 500;
/// The files changed last that are kept, newest first.
const RECENT_KEPT: usize = 16;
/// The changes per second are counted over this long …
const RATE_WINDOW: Duration = Duration::from_secs(2);
/// … in steps of this.
const BEAT: Duration = Duration::from_millis(250);

/// What happened to a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// New (or moved here).
    Created,
    /// Its contents changed.
    Modified,
    /// Renamed or moved.
    Renamed,
    /// Deleted (or moved away).
    Removed,
}

/// A change as the activity takes it, the disk asked already (see
/// [`heard`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// A file came or changed, with its size then.
    File {
        /// The file.
        path: PathBuf,
        /// What happened.
        kind: Kind,
        /// Its size then.
        size: u64,
    },
    /// Renamed or moved: a file with its size, or a folder (`None`) with
    /// everything in it.
    Renamed {
        /// The old path.
        from: PathBuf,
        /// The new one.
        to: PathBuf,
        /// The file's size; `None` for a folder.
        size: Option<u64>,
    },
    /// Gone: a file, or a folder with everything in it.
    Removed(PathBuf),
}

/// What `changes` tell of files, asking the disk what they do not tell:
/// whether something new is a file (folders are left out), and its size.
/// Meant for the watcher's own thread.
pub fn heard(changes: &[Change]) -> Vec<Heard> {
    let file_size = |path: &Path| std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file).map(|meta| meta.len());
    changes
        .iter()
        .filter_map(|change| match change {
            Change::Modified { path, size, .. } => Some(Heard::File { path: path.clone(), kind: Kind::Modified, size: *size }),
            Change::Created(path) => file_size(path).map(|size| Heard::File { path: path.clone(), kind: Kind::Created, size }),
            Change::Renamed { from, to } => Some(match std::fs::metadata(to) {
                Ok(meta) => Heard::Renamed { from: from.clone(), to: to.clone(), size: meta.is_file().then_some(meta.len()) },
                // Gone again already: all that is left to tell.
                Err(_) => Heard::Removed(from.clone()),
            }),
            Change::Removed(path) => Some(Heard::Removed(path.clone())),
            Change::Unknown(_) | Change::Lost => None,
        })
        .collect()
}

/// Where the system and the programs keep files of their own, which
/// change all the time without the user doing anything: the system's
/// folders (Windows, Program Files, ProgramData; /System, /Library;
/// /usr, /var …), the programs' data (AppData; ~/Library; what starts with
/// a dot in the home folder), the temporary folder, and what the system
/// keeps anywhere ($Recycle.Bin, System Volume Information, pagefile.sys,
/// NTUSER.DAT, .DS_Store, .Spotlight-V100 …).
#[derive(Clone, Debug, Default)]
pub struct SystemPlaces {
    /// The folders, as compared (see [`comparable`]), without a separator
    /// at the end.
    folders: Vec<String>,
    /// The home folder, as compared: what starts with a dot right in it
    /// is the programs' (`.cache`, `.config`, `.cargo`).
    home: Option<String>,
    /// Folder and file names that are the system's anywhere.
    names: ExclusionMatcher,
}

/// Folder names that are the system's wherever they are.
const SYSTEM_FOLDER_NAMES: &[&str] = &[
    "$Recycle.Bin", "System Volume Information", "$Extend", "Config.Msi", "$WinREAgent", "$SysReset", "$Windows.~BT",
    "$Windows.~WS", ".Spotlight-V100", ".fseventsd", ".DocumentRevisions-V100", ".TemporaryItems", ".Trashes", ".Trash",
    ".Trash-*", "lost+found",
];

/// File names that are the system's wherever they are.
const SYSTEM_FILE_NAMES: &[&str] = &[
    "pagefile.sys", "hiberfil.sys", "swapfile.sys", "DumpStack.log*", "NTUSER.DAT*", "ntuser.ini", "UsrClass.dat*",
    "desktop.ini", "Thumbs.db", ".DS_Store", ".localized",
];

impl SystemPlaces {
    /// This system's, as its environment tells them.
    pub fn here() -> Self {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let home = if cfg!(windows) { var("USERPROFILE") } else { var("HOME") };
        let mut folders: Vec<PathBuf> = Vec::new();
        if cfg!(windows) {
            let vars = ["SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP"];
            folders.extend(vars.into_iter().filter_map(var));
        } else {
            let system: &[&str] = if cfg!(target_os = "macos") {
                &["/System", "/Library", "/private", "/usr", "/bin", "/sbin", "/opt", "/cores", "/dev"]
            } else {
                &["/proc", "/sys", "/dev", "/run", "/tmp", "/var", "/usr", "/etc", "/boot", "/snap", "/lib", "/lib32", "/lib64", "/bin", "/sbin", "/opt", "/srv"]
            };
            folders.extend(system.iter().map(PathBuf::from));
            folders.extend(var("TMPDIR"));
            if cfg!(target_os = "macos") {
                folders.extend(home.as_ref().map(|home| home.join("Library")));
            }
        }
        Self::new(folders, home)
    }

    /// The system's files in these `folders`, programs' data in `home`
    /// (what starts with a dot right in it) – and the system's names
    /// anywhere.
    pub fn new(folders: Vec<PathBuf>, home: Option<PathBuf>) -> Self {
        let folder = |path: &Path| Some(comparable(path).trim_end_matches(MAIN_SEPARATOR).to_string()).filter(|f| !f.is_empty());
        let names = Exclusions {
            folders: SYSTEM_FOLDER_NAMES.iter().map(|name| name.to_string()).collect(),
            files: SYSTEM_FILE_NAMES.iter().map(|name| name.to_string()).collect(),
            ..Default::default()
        };
        Self { folders: folders.iter().filter_map(|f| folder(f)).collect(), home: home.as_deref().and_then(folder), names: names.matcher() }
    }

    /// Whether the file at `path` is the system's or a program's own.
    pub fn holds(&self, path: &Path) -> bool {
        let text = comparable(path);
        self.folders.iter().any(|folder| below(&text, folder).is_some())
            || self.home.as_deref().and_then(|home| below(&text, home)).is_some_and(|rest| rest.starts_with('.'))
            || self.names.excludes_file_path(path, None)
    }
}

/// Whether names differ by case only where it matters: not on Windows and
/// macOS.
const ANY_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// A path as compared with the system's folders: its separators the
/// system's, lower case where case does not matter.
fn comparable(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = if cfg!(windows) { text.replace('/', "\\") } else { text.into_owned() };
    if ANY_CASE { text.to_lowercase() } else { text }
}

/// What follows `folder` in `path` (without the separator), if `path` is
/// `folder` or lies below it.
fn below<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(folder)?;
    if rest.is_empty() { Some(rest) } else { rest.strip_prefix(MAIN_SEPARATOR) }
}

/// What the activity leaves out: none of it, at first.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    /// The system's files: never among the files changed last (nor in
    /// their rate); in the log only with `log_system`.
    pub system: Option<Arc<SystemPlaces>>,
    /// The log keeps the system's files too (a Changes panel shows them).
    pub log_system: bool,
    /// The user's own exclusions, when they are on.
    pub own: Option<ExclusionMatcher>,
}

impl Filter {
    /// Whether the file at `path` (of `size`, if known) counts among the
    /// files changed last.
    pub fn passes(&self, path: &Path, size: Option<u64>) -> bool {
        !self.is_system(path) && self.own_passes(path, size)
    }

    /// Whether it counts in the log.
    pub fn logs(&self, path: &Path, size: Option<u64>) -> bool {
        (self.log_system || !self.is_system(path)) && self.own_passes(path, size)
    }

    fn is_system(&self, path: &Path) -> bool {
        self.system.as_ref().is_some_and(|system| system.holds(path))
    }

    fn own_passes(&self, path: &Path, size: Option<u64>) -> bool {
        !self.own.as_ref().is_some_and(|own| own.excludes_file_path(path, size))
    }
}

/// A file changed lately (see [`Activity::recent`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    /// The file.
    pub path: PathBuf,
    /// When it changed last.
    pub at: SystemTime,
}

/// A file in the log (see [`Activity::log`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// What happened (new stays new while it is changed further).
    pub kind: Kind,
    /// How often it changed since the log began.
    pub changes: u32,
    /// When it changed first in the log, …
    pub first: SystemTime,
    /// … and last.
    pub last: SystemTime,
    /// Its size as last reported (`None`: not told yet).
    pub size: Option<u64>,
    /// When it changed last, by the clock that only goes forward.
    pub seen: Instant,
}

/// The files changed since someone began to look.
struct Log {
    since: SystemTime,
    entries: HashMap<PathBuf, Entry>,
    /// How many look (a panel each).
    lookers: usize,
    /// Paused: it takes nothing in (see [`Activity::pause_log`]).
    paused: bool,
}

/// Shared between the watcher's thread, which feeds it, and the windows.
pub type Shared = Arc<Mutex<Activity>>;

/// What changed on disk lately (see the module's text).
pub struct Activity {
    filter: Filter,
    /// Newest first, each file once.
    recent: VecDeque<Recent>,
    /// What the beats count from.
    origin: Instant,
    /// Changes counted per [`BEAT`] (by its number since `origin`), the
    /// oldest first, within [`RATE_WINDOW`].
    beats: VecDeque<(u64, u32)>,
    log: Option<Log>,
    /// Counts up whenever what it holds changed.
    generation: u64,
}

impl Activity {
    /// Nothing heard yet; the beats count from `origin`.
    pub fn new(filter: Filter, origin: Instant) -> Self {
        Self { filter, recent: VecDeque::new(), origin, beats: VecDeque::new(), log: None, generation: 0 }
    }

    /// The activity held for the watcher's thread and the windows.
    pub fn shared(filter: Filter) -> Shared {
        Arc::new(Mutex::new(Self::new(filter, Instant::now())))
    }

    /// The shared activity locked (also after a thread panicked holding
    /// it: it only counts).
    pub fn lock(shared: &Shared) -> MutexGuard<'_, Activity> {
        shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For [`Watcher::with_tap`](crate::watch::Watcher::with_tap): asks
    /// the disk what the changes do not tell, then takes them in – when
    /// they are reported.
    pub fn tap(shared: &Shared) -> Tap {
        let shared = shared.clone();
        Box::new(move |changes| {
            let heard = heard(changes);
            if !heard.is_empty() {
                Self::lock(&shared).take(&heard, Instant::now(), SystemTime::now());
            }
        })
    }

    /// Takes in what was heard `now` (at `at` by the wall clock).
    pub fn take(&mut self, heard: &[Heard], now: Instant, at: SystemTime) {
        for heard in heard {
            match heard {
                Heard::File { path, kind, size } => self.touch(path, *kind, Some(*size), None, now, at),
                Heard::Renamed { from, to, size: Some(size) } => {
                    let before = self.forget(from);
                    self.touch(to, Kind::Renamed, Some(*size), before, now, at);
                }
                Heard::Renamed { from, to, size: None } => self.move_below(from, to),
                Heard::Removed(path) => self.removed(path, now, at),
            }
        }
        self.generation += 1;
    }

    /// `path` changed (`kind`): first in the files changed last, counted,
    /// and in the log – where `before` is what the log had of it under
    /// its old name – as far as the filter lets it.
    fn touch(&mut self, path: &Path, kind: Kind, size: Option<u64>, before: Option<Entry>, now: Instant, at: SystemTime) {
        if self.filter.passes(path, size) {
            self.beat(now);
            self.recent.retain(|recent| recent.path != path);
            self.recent.push_front(Recent { path: path.to_path_buf(), at });
            self.recent.truncate(RECENT_KEPT);
        }
        if !self.filter.logs(path, size) {
            return;
        }
        let Some(log) = self.taking_log() else { return };
        if !log.entries.contains_key(path) && log.entries.len() >= LOG_KEPT {
            let oldest = log.entries.iter().min_by_key(|(_, entry)| entry.seen).map(|(path, _)| path.clone());
            if let Some(oldest) = oldest {
                log.entries.remove(&oldest);
            }
        }
        let entry = log
            .entries
            .entry(path.to_path_buf())
            .or_insert_with(|| before.unwrap_or(Entry { kind, changes: 0, first: at, last: at, size, seen: now }));
        entry.kind = match (entry.kind, kind) {
            // Changed further, it is still new.
            (Kind::Created, Kind::Modified) if entry.changes > 0 => Kind::Created,
            (_, kind) => kind,
        };
        entry.changes += 1;
        entry.last = at;
        entry.seen = now;
        if size.is_some() {
            entry.size = size;
        }
    }

    /// `path` is gone, or a folder with it: out of the files changed last;
    /// in the log, what it had there is marked gone.
    fn removed(&mut self, path: &Path, now: Instant, at: SystemTime) {
        let (counts, logs) = (self.filter.passes(path, None), self.filter.logs(path, None));
        if counts {
            let before = self.recent.len();
            self.recent.retain(|recent| !recent.path.starts_with(path));
            let mut any = self.recent.len() != before;
            // Counted where the log had it too.
            any |= self.log.iter().flat_map(|log| log.entries.iter()).any(|(file, entry)| file.starts_with(path) && entry.kind != Kind::Removed);
            if any {
                self.beat(now);
            }
        }
        if !logs {
            return;
        }
        let entries = self.taking_log().into_iter().flat_map(|log| log.entries.iter_mut());
        for (_, entry) in entries.filter(|(file, entry)| file.starts_with(path) && entry.kind != Kind::Removed) {
            entry.kind = Kind::Removed;
            entry.changes += 1;
            entry.last = at;
            entry.seen = now;
        }
    }

    /// The file `path` has another name now: out of the files changed
    /// last; what the log had of it.
    fn forget(&mut self, path: &Path) -> Option<Entry> {
        self.recent.retain(|recent| recent.path != path);
        self.taking_log().and_then(|log| log.entries.remove(path))
    }

    /// A folder was renamed or moved: what was below `from` is below `to`
    /// – unless left out there.
    fn move_below(&mut self, from: &Path, to: &Path) {
        let moved = |path: &Path| path.strip_prefix(from).ok().map(|rest| to.join(rest));
        let filter = &self.filter;
        for recent in &mut self.recent {
            if let Some(path) = moved(&recent.path) {
                recent.path = path;
            }
        }
        self.recent.retain(|recent| filter.passes(&recent.path, None));
        if let Some(log) = self.log.as_mut().filter(|log| !log.paused) {
            let below: Vec<PathBuf> = log.entries.keys().filter(|path| path.starts_with(from)).cloned().collect();
            for old in below {
                let (Some(entry), Some(new)) = (log.entries.remove(&old), moved(&old)) else { continue };
                if filter.logs(&new, entry.size) {
                    log.entries.insert(new, entry);
                }
            }
        }
    }

    /// The log, while it takes changes in (someone looks, not paused).
    fn taking_log(&mut self) -> Option<&mut Log> {
        self.log.as_mut().filter(|log| !log.paused)
    }

    /// One change counted `now`.
    fn beat(&mut self, now: Instant) {
        let beat = self.beat_of(now);
        match self.beats.back_mut() {
            Some((last, count)) if *last == beat => *count += 1,
            _ => self.beats.push_back((beat, 1)),
        }
        let first = beat.saturating_sub(beats_in_window() - 1);
        while self.beats.front().is_some_and(|&(b, _)| b < first) {
            self.beats.pop_front();
        }
    }

    fn beat_of(&self, now: Instant) -> u64 {
        (now.saturating_duration_since(self.origin).as_millis() / BEAT.as_millis()) as u64
    }

    /// Changes per second that the filter lets through, over the last
    /// [`RATE_WINDOW`] up to `now`.
    pub fn rate(&self, now: Instant) -> f64 {
        let beat = self.beat_of(now);
        let first = beat.saturating_sub(beats_in_window() - 1);
        let counted: u32 = self.beats.iter().filter(|&&(b, _)| b >= first && b <= beat).map(|&(_, count)| count).sum();
        f64::from(counted) / RATE_WINDOW.as_secs_f64()
    }

    /// The `n` files changed last, newest first.
    pub fn recent(&self, n: usize) -> Vec<Recent> {
        self.recent.iter().take(n).cloned().collect()
    }

    /// Counts up whenever what it holds changed.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// What is left out.
    pub fn filter(&self) -> &Filter {
        &self.filter
    }

    /// Leaves out what `filter` leaves out – from now on, and what it holds
    /// already.
    pub fn set_filter(&mut self, filter: Filter) {
        self.recent.retain(|recent| filter.passes(&recent.path, None));
        if let Some(log) = &mut self.log {
            log.entries.retain(|path, entry| filter.logs(path, entry.size));
        }
        self.filter = filter;
        self.generation += 1;
    }

    /// Someone begins to look (a panel opens): the log begins at `at`,
    /// unless someone looks already.
    pub fn open_log(&mut self, at: SystemTime) {
        match &mut self.log {
            Some(log) => log.lookers += 1,
            None => self.log = Some(Log { since: at, entries: HashMap::new(), lookers: 1, paused: false }),
        }
        self.generation += 1;
    }

    /// Someone stops looking: once nobody does, the log is dropped.
    pub fn close_log(&mut self) {
        if let Some(log) = &mut self.log {
            log.lookers = log.lookers.saturating_sub(1);
            if log.lookers == 0 {
                self.log = None;
            }
        }
        self.generation += 1;
    }

    /// The log begins anew at `at` ("Reset").
    pub fn reset_log(&mut self, at: SystemTime) {
        if let Some(log) = &mut self.log {
            log.since = at;
            log.entries.clear();
        }
        self.generation += 1;
    }

    /// Paused, the log takes nothing in – what it holds stays as it is
    /// (the files changed last and the rate go on); resumed, it counts on.
    pub fn pause_log(&mut self, paused: bool) {
        if let Some(log) = &mut self.log
            && log.paused != paused
        {
            log.paused = paused;
            self.generation += 1;
        }
    }

    /// The log is paused.
    pub fn log_paused(&self) -> bool {
        self.log.as_ref().is_some_and(|log| log.paused)
    }

    /// Since when the log counts, while someone looks.
    pub fn log_since(&self) -> Option<SystemTime> {
        self.log.as_ref().map(|log| log.since)
    }

    /// The files in the log, in no order.
    pub fn log(&self) -> Vec<(PathBuf, Entry)> {
        self.log.as_ref().map(|log| log.entries.iter().map(|(path, entry)| (path.clone(), entry.clone())).collect()).unwrap_or_default()
    }
}

/// How many beats make the window the rate is counted over.
fn beats_in_window() -> u64 {
    (RATE_WINDOW.as_millis() / BEAT.as_millis()) as u64
}

#[cfg(test)]
mod tests {
    use super::{Activity, Entry, Filter, Heard, Kind, LOG_KEPT, RECENT_KEPT, SystemPlaces};
    use crate::search::{ExclusionKind, Exclusions};
    use crate::watch::Change;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime};

    /// A path below a root of this system (`C:\` or `/`).
    fn p(rest: &str) -> PathBuf {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let rest = if cfg!(windows) { rest.replace('/', "\\") } else { rest.to_string() };
        PathBuf::from(format!("{root}{rest}"))
    }

    fn file(path: &str, kind: Kind, size: u64) -> Heard {
        Heard::File { path: p(path), kind, size }
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds)
    }

    fn recent(activity: &Activity) -> Vec<PathBuf> {
        activity.recent(usize::MAX).into_iter().map(|r| r.path).collect()
    }

    fn logged(activity: &Activity, path: &str) -> Option<Entry> {
        activity.log().into_iter().find(|(file, _)| *file == p(path)).map(|(_, entry)| entry)
    }

    /// The files changed last, newest first, each once; a file gone, or
    /// renamed, leaves (renamed, under its new name); folders are not
    /// files.
    #[test]
    fn the_files_changed_last() {
        let t = Instant::now();
        let mut activity = Activity::new(Filter::default(), t);
        activity.take(&[file("a/1.txt", Kind::Modified, 1), file("a/2.txt", Kind::Created, 1)], t, at(0));
        activity.take(&[file("a/1.txt", Kind::Modified, 2)], t, at(1));
        assert_eq!(recent(&activity), [p("a/1.txt"), p("a/2.txt")]);
        assert_eq!(activity.recent(1)[0].at, at(1), "when it changed last");

        activity.take(&[Heard::Renamed { from: p("a/2.txt"), to: p("a/3.txt"), size: Some(1) }], t, at(2));
        assert_eq!(recent(&activity), [p("a/3.txt"), p("a/1.txt")]);
        activity.take(&[Heard::Renamed { from: p("a"), to: p("b"), size: None }], t, at(3));
        assert_eq!(recent(&activity), [p("b/3.txt"), p("b/1.txt")], "the folder renamed");
        activity.take(&[Heard::Removed(p("b/1.txt"))], t, at(4));
        assert_eq!(recent(&activity), [p("b/3.txt")]);
        activity.take(&[Heard::Removed(p("b"))], t, at(5));
        assert!(recent(&activity).is_empty(), "with its folder");

        for n in 0..RECENT_KEPT + 5 {
            activity.take(&[file(&format!("c/{n}.txt"), Kind::Modified, 1)], t, at(10));
        }
        assert_eq!(activity.recent(usize::MAX).len(), RECENT_KEPT);
        assert_eq!(activity.recent(4).len(), 4);
    }

    /// What the watcher tells of files, the disk asked for the rest: a new
    /// folder is no file; a rename to what is gone again is a removal.
    #[test]
    fn heard_from_the_watcher() {
        let dir = std::env::temp_dir().join(format!("platzwart-activity-heard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Ordner")).unwrap();
        std::fs::write(dir.join("neu.txt"), "12345").unwrap();
        let changes = [
            Change::Created(dir.join("Ordner")),
            Change::Created(dir.join("neu.txt")),
            Change::Modified { path: dir.join("x.txt"), size: 7, allocated: 8, compressed: false, modified: 0 },
            Change::Renamed { from: dir.join("alt.txt"), to: dir.join("neu.txt") },
            Change::Renamed { from: dir.join("Alt"), to: dir.join("Ordner") },
            Change::Renamed { from: dir.join("a.txt"), to: dir.join("weg.txt") },
            Change::Removed(dir.join("y.txt")),
            Change::Unknown(dir.clone()),
            Change::Lost,
        ];
        assert_eq!(
            super::heard(&changes),
            [
                Heard::File { path: dir.join("neu.txt"), kind: Kind::Created, size: 5 },
                Heard::File { path: dir.join("x.txt"), kind: Kind::Modified, size: 7 },
                Heard::Renamed { from: dir.join("alt.txt"), to: dir.join("neu.txt"), size: Some(5) },
                Heard::Renamed { from: dir.join("Alt"), to: dir.join("Ordner"), size: None },
                Heard::Removed(dir.join("a.txt")),
                Heard::Removed(dir.join("y.txt")),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The system's folders, the programs' data, the system's names
    /// anywhere – and nothing else.
    #[test]
    fn system_files() {
        let places = SystemPlaces::new(vec![p("Windows"), p("Users/jan/AppData/")], Some(p("Users/jan")));
        assert!(places.holds(&p("Windows/System32/config/SOFTWARE")));
        assert!(places.holds(&p("Windows")));
        assert!(places.holds(&p("Users/jan/AppData/Local/x.log")), "a folder given with a separator at the end");
        assert!(places.holds(&p("Users/jan/.cache/x")), "a dot folder in the home folder");
        assert!(places.holds(&p("Users/jan/.bash_history")));
        assert!(places.holds(&p("Users/jan/NTUSER.DAT{016888bd}.TM.blf")), "the system's names anywhere");
        assert!(places.holds(&p("D/$Recycle.Bin/S-1-5/$R1.txt")));
        assert!(places.holds(&p("Users/jan/Bilder/.DS_Store")));
        assert!(!places.holds(&p("Windows-Spiele/x.txt")), "only below the folder");
        assert!(!places.holds(&p("Users/jan/Projekt/.git/index")), "a dot folder deeper down is the user's");
        assert!(!places.holds(&p("Users/jan/Dokumente/Brief.docx")));
        assert!(!places.holds(&p("Users/janine/.cache/x")), "another home folder");
        assert_eq!(places.holds(&p("WINDOWS/notepad.exe")), cfg!(any(windows, target_os = "macos")), "case where it does not matter");
        assert!(!SystemPlaces::new(Vec::new(), None).holds(&p("Windows/x")), "nothing given: only names");
    }

    /// Paused, the log takes nothing in – new files, changes, renames,
    /// deletions – and keeps what it holds; the files changed last and the
    /// rate go on. A filter set meanwhile still leaves out; "Reset" empties
    /// it and it stays paused. Resumed, it counts on.
    #[test]
    fn a_paused_log_takes_nothing() {
        let t = Instant::now();
        let mut activity = Activity::new(Filter::default(), t);
        activity.pause_log(true);
        assert!(!activity.log_paused(), "no log: nothing to pause");
        activity.open_log(at(0));
        activity.take(&[file("a.txt", Kind::Modified, 1), file("b.log", Kind::Modified, 1)], t, at(0));
        let generation = activity.generation();
        activity.pause_log(true);
        assert!(activity.log_paused() && activity.generation() > generation, "told to the panels");
        let held = activity.log().len();
        activity.take(&[file("a.txt", Kind::Modified, 2), file("c.txt", Kind::Created, 1)], t, at(1));
        activity.take(&[Heard::Renamed { from: p("b.log"), to: p("d.log"), size: Some(1) }], t, at(1));
        activity.take(&[Heard::Removed(p("a.txt"))], t, at(1));
        activity.take(&[Heard::Renamed { from: p(""), to: p("neu"), size: None }], t, at(1));
        assert_eq!(activity.log().len(), held);
        let a = logged(&activity, "a.txt").expect("still there");
        assert_eq!((a.changes, a.kind, a.size), (1, Kind::Modified, Some(1)), "as it was");
        assert!(logged(&activity, "b.log").is_some() && logged(&activity, "c.txt").is_none());
        assert_eq!(recent(&activity)[0], p("neu/d.log"), "the files changed last go on");
        assert!(activity.rate(t) > 1.0, "and the rate");

        let mut own = Exclusions::default();
        own.add(ExclusionKind::Extension, "log".into());
        activity.set_filter(Filter { own: Some(own.matcher()), ..Filter::default() });
        assert!(logged(&activity, "b.log").is_none(), "left out, also while paused");
        activity.reset_log(at(2));
        assert!(activity.log().is_empty() && activity.log_paused(), "reset: empty, still paused");
        activity.take(&[file("e.txt", Kind::Modified, 1)], t, at(3));
        assert!(activity.log().is_empty());

        activity.pause_log(false);
        activity.take(&[file("e.txt", Kind::Modified, 1)], t, at(4));
        assert_eq!(logged(&activity, "e.txt").map(|e| e.changes), Some(1), "resumed: counted on");
        activity.close_log();
        activity.open_log(at(5));
        activity.pause_log(true);
        activity.close_log();
        activity.open_log(at(6));
        assert!(!activity.log_paused(), "a new log is not paused");
    }

    /// The filter leaves out the system's files and what the own
    /// exclusions name; what it holds already, too, when it is set.
    #[test]
    fn filtered() {
        let t = Instant::now();
        let mut activity = Activity::new(Filter::default(), t);
        activity.open_log(at(0));
        let heard = [file("Windows/a.dll", Kind::Modified, 1), file("Users/jan/x.log", Kind::Modified, 1), file("Users/jan/y.txt", Kind::Modified, 1)];
        activity.take(&heard, t, at(0));
        assert_eq!(activity.recent(9).len(), 3, "nothing left out yet");

        let mut own = Exclusions::default();
        own.add(ExclusionKind::Extension, "log".into());
        let system = Arc::new(SystemPlaces::new(vec![p("Windows")], None));
        activity.set_filter(Filter { system: Some(system.clone()), log_system: false, own: Some(own.matcher()) });
        assert_eq!(recent(&activity), [p("Users/jan/y.txt")], "what it holds already");
        assert_eq!(activity.log().len(), 1);
        activity.take(&heard, t, at(1));
        assert_eq!(recent(&activity), [p("Users/jan/y.txt")], "and from now on");
        assert_eq!(logged(&activity, "Users/jan/y.txt").unwrap().changes, 2);
        assert_eq!(activity.log().len(), 1);
        assert_eq!(activity.rate(t), 2.0, "only what passes is counted: 3 before the filter, 1 after it – 4 in 2 s");

        // The log may keep the system's files: never the files changed
        // last, nor their rate; the own exclusions still apply to both.
        activity.set_filter(Filter { system: Some(system), log_system: true, own: Some(own.matcher()) });
        activity.take(&heard, t, at(2));
        assert_eq!(recent(&activity), [p("Users/jan/y.txt")], "no system file among the files changed last");
        assert_eq!(logged(&activity, "Windows/a.dll").map(|e| e.changes), Some(1), "but in the log");
        assert!(logged(&activity, "Users/jan/x.log").is_none(), "the own exclusions in the log too");
        assert_eq!(activity.rate(t), 2.5, "the system file not counted: 5 in 2 s");
        activity.take(&[Heard::Removed(p("Windows/a.dll"))], t, at(3));
        assert_eq!(logged(&activity, "Windows/a.dll").map(|e| e.kind), Some(Kind::Removed), "gone, in the log");
        assert_eq!(activity.rate(t), 2.5, "not counted either");
    }

    /// Changes per second over the last two seconds.
    #[test]
    fn changes_per_second() {
        let t = Instant::now();
        let mut activity = Activity::new(Filter::default(), t);
        assert_eq!(activity.rate(t), 0.0);
        let many = |n: usize| (0..n).map(|i| file(&format!("a/{i}.txt"), Kind::Modified, 1)).collect::<Vec<_>>();
        activity.take(&many(10), t, at(0));
        activity.take(&many(6), t + Duration::from_millis(1000), at(1));
        assert_eq!(activity.rate(t + Duration::from_millis(1100)), 8.0, "16 in 2 s");
        assert_eq!(activity.rate(t + Duration::from_millis(2600)), 3.0, "the first 10 are past");
        assert_eq!(activity.rate(t + Duration::from_secs(4)), 0.0, "all past");
        // Gone is a change too – of a file known to have been there.
        let mut activity = Activity::new(Filter::default(), t);
        activity.open_log(at(0));
        activity.take(&[Heard::Removed(p("a/unbekannt.txt"))], t, at(0));
        assert_eq!(activity.rate(t), 0.0, "nothing known there");
        activity.take(&[file("a/1.txt", Kind::Created, 1), Heard::Removed(p("a/1.txt"))], t, at(0));
        assert_eq!(activity.rate(t), 1.0, "created and deleted: 2 in 2 s");
    }

    /// The log: only while someone looks, how often each file changed,
    /// what happened last; at most [`LOG_KEPT`] files – the one changed
    /// longest ago goes –; "Reset" begins anew; it ends when the last
    /// one stops looking.
    #[test]
    fn the_log() {
        let t = Instant::now();
        let mut activity = Activity::new(Filter::default(), t);
        activity.take(&[file("a/vorher.txt", Kind::Modified, 1)], t, at(0));
        assert!(activity.log().is_empty() && activity.log_since().is_none(), "nobody looks");

        activity.open_log(at(1));
        assert_eq!(activity.log_since(), Some(at(1)));
        activity.take(&[file("a/neu.txt", Kind::Created, 0), file("a/neu.txt", Kind::Modified, 10)], t, at(2));
        activity.take(&[file("a/neu.txt", Kind::Modified, 25), file("a/alt.txt", Kind::Modified, 3)], t, at(3));
        let neu = logged(&activity, "a/neu.txt").unwrap();
        assert_eq!((neu.kind, neu.changes, neu.first, neu.last, neu.size), (Kind::Created, 3, at(2), at(3), Some(25)), "new while changed further");
        assert!(logged(&activity, "a/vorher.txt").is_none(), "from before the log");

        activity.take(&[Heard::Renamed { from: p("a/neu.txt"), to: p("a/umbenannt.txt"), size: Some(25) }], t, at(4));
        let renamed = logged(&activity, "a/umbenannt.txt").unwrap();
        assert_eq!((renamed.kind, renamed.changes, renamed.first), (Kind::Renamed, 4, at(2)), "its count goes along");
        assert!(logged(&activity, "a/neu.txt").is_none());
        activity.take(&[Heard::Renamed { from: p("a"), to: p("b"), size: None }], t, at(5));
        assert!(logged(&activity, "b/umbenannt.txt").is_some() && logged(&activity, "b/alt.txt").is_some(), "the folder renamed");
        activity.take(&[Heard::Removed(p("b"))], t, at(6));
        let gone = logged(&activity, "b/alt.txt").unwrap();
        assert_eq!((gone.kind, gone.changes, gone.last), (Kind::Removed, 2, at(6)), "gone with its folder");
        activity.take(&[file("b/alt.txt", Kind::Created, 1)], t, at(7));
        assert_eq!(logged(&activity, "b/alt.txt").unwrap().kind, Kind::Created, "there again");

        // Full: the file changed longest ago goes.
        activity.reset_log(at(8));
        assert!(activity.log().is_empty() && activity.log_since() == Some(at(8)), "reset");
        for n in 0..LOG_KEPT {
            activity.take(&[file(&format!("c/{n}.txt"), Kind::Modified, 1)], t + Duration::from_millis(n as u64), at(9));
        }
        activity.take(&[file("c/0.txt", Kind::Modified, 1)], t + Duration::from_secs(10), at(10));
        activity.take(&[file("c/neu.txt", Kind::Modified, 1)], t + Duration::from_secs(11), at(11));
        assert_eq!(activity.log().len(), LOG_KEPT);
        assert!(logged(&activity, "c/1.txt").is_none(), "changed longest ago");
        assert!(logged(&activity, "c/0.txt").is_some() && logged(&activity, "c/neu.txt").is_some());

        // Two look; one stops: it goes on; both stop: it ends.
        activity.open_log(at(12));
        assert_eq!(activity.log_since(), Some(at(8)), "the one there was");
        activity.close_log();
        assert_eq!(activity.log().len(), LOG_KEPT);
        activity.close_log();
        assert!(activity.log_since().is_none() && activity.log().is_empty());
        activity.take(&[file("c/2.txt", Kind::Modified, 1)], t, at(13));
        assert!(activity.log().is_empty());
    }

    /// Through the tap the activity hears what happens as it is reported,
    /// though nobody asks the watcher for its changes.
    #[test]
    fn hears_through_the_tap() {
        let dir = std::env::temp_dir().join(format!("platzwart-activity-tap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shared = Activity::shared(Filter::default());
        let mut watcher = crate::watch::Watcher::with_tap(Some(Activity::tap(&shared))).expect("a watcher");
        watcher.set(&[(dir.clone(), false)]);
        let written = dir.join("geschrieben.txt");
        std::fs::write(&written, "123").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !Activity::lock(&shared).recent(9).iter().any(|r| r.path == written) {
            assert!(Instant::now() < deadline, "heard: {:?}", Activity::lock(&shared).recent(9));
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
