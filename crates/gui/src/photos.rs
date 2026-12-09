//! What photos tell about themselves (EXIF) for the lists and the preview:
//! read on two threads of their own – the file wanted last first, so what
//! is in view comes first –, kept by path (read again when the file
//! changed), taken in every [`POLL`](crate::background::POLL) while some are coming (see
//! `crate::background`). One store per thread (the app's); what was read
//! is shared with the threads building lists sorted by it (see [`known`]).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use gpui_kit::{Context, EntityId, Task};
use platzwart_core::photo::{self, Photo, Taken};

use crate::background::{self, Outcome, Readers, TakenIn};

/// Threads reading photos.
const READERS: usize = 2;
/// A file wanted again within this time keeps its place in the line.
const AGAIN: Duration = Duration::from_millis(200);

/// By path: the file's modification time when read, and what it told.
type Known = HashMap<PathBuf, (i64, Option<Arc<Photo>>)>;

#[cfg(not(test))]
static KNOWN: std::sync::LazyLock<RwLock<Known>> = std::sync::LazyLock::new(RwLock::default);

// In tests each its own: their threads – gpui's – are the test's thread.
#[cfg(test)]
thread_local! {
    static KNOWN: RwLock<Known> = RwLock::default();
}

fn read_known<R>(f: impl FnOnce(&Known) -> R) -> R {
    #[cfg(not(test))]
    return f(&KNOWN.read().unwrap_or_else(PoisonError::into_inner));
    #[cfg(test)]
    return KNOWN.with(|known| f(&known.read().unwrap_or_else(PoisonError::into_inner)));
}

fn write_known<R>(f: impl FnOnce(&mut Known) -> R) -> R {
    #[cfg(not(test))]
    return f(&mut KNOWN.write().unwrap_or_else(PoisonError::into_inner));
    #[cfg(test)]
    return KNOWN.with(|known| f(&mut known.write().unwrap_or_else(PoisonError::into_inner)));
}

struct Store {
    /// Asked for: the file's modification time then.
    pending: HashMap<PathBuf, i64>,
    /// The views that asked: told when something arrives.
    watchers: HashSet<EntityId>,
    /// Counts the arrivals: lists sorted by what photos tell sort anew.
    generation: u64,
    readers: Readers<Line>,
    results: async_channel::Receiver<Outcome<PathBuf, Option<Photo>>>,
    receiving: Option<Task<()>>,
}

/// The files to read: a stack, the one wanted last on top.
#[derive(Default)]
struct Line {
    stack: Vec<PathBuf>,
    /// In the line, and when last put on top.
    queued: HashMap<PathBuf, Instant>,
}

impl Line {
    /// `path` is wanted (again): on top – unless it was put there a moment ago.
    fn want(&mut self, path: &Path, now: Instant) {
        if let Some(at) = self.queued.get(path)
            && now.saturating_duration_since(*at) < AGAIN
        {
            return;
        }
        self.queued.insert(path.to_path_buf(), now);
        self.stack.push(path.to_path_buf());
    }

    /// The next file to read (older copies further down are skipped later).
    fn pop(&mut self) -> Option<PathBuf> {
        while let Some(path) = self.stack.pop() {
            if self.queued.remove(&path).is_some() {
                return Some(path);
            }
        }
        None
    }
}

impl background::Line for Line {
    type Wish = PathBuf;

    /// The one wanted last; none is ever given up.
    fn next(&mut self, _: Instant) -> (Option<PathBuf>, Vec<PathBuf>) {
        (self.pop(), Vec::new())
    }
}

thread_local! {
    static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        f(store.get_or_insert_with(start))
    })
}

fn start() -> Store {
    let (readers, results) = Readers::start(READERS, "photos", |path: &PathBuf| photo::read(path));
    Store { pending: HashMap::new(), watchers: HashSet::new(), generation: 0, readers, results, receiving: None }
}

/// What the photo at `path` tells, if read already (`Some(None)`: nothing)
/// – also on a thread.
pub fn known(path: &Path, modified: i64) -> Option<Option<Arc<Photo>>> {
    read_known(|known| known.get(path).filter(|(m, _)| *m == modified).map(|(_, photo)| photo.clone()))
}

/// Whether the photo at `path` wants reading: a photo not read yet (or
/// changed since) – also on a thread; [`want`] it on the window's.
pub fn unknown(path: &Path, modified: i64) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    photo::is_photo(&name) && known(path, modified).is_none()
}

/// Wants the photo at `path` read, unless known already (or no photo).
pub fn want(path: &Path, modified: i64) {
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    if !photo::is_photo(&name) {
        return;
    }
    if known(path, modified).is_some() {
        return;
    }
    with(|store| {
        store.pending.insert(path.to_path_buf(), modified);
        store.readers.want(|line, now| line.want(path, now));
    });
}

/// What the photo at `path` tells, if read already; else wants it read,
/// and `cx`'s view is drawn again when it arrives.
pub fn get<T: 'static>(path: &Path, modified: i64, cx: &mut Context<T>) -> Option<Arc<Photo>> {
    if let Some(known) = known(path, modified) {
        return known;
    }
    want(path, modified);
    watch(cx);
    None
}

/// `cx`'s view is drawn again whenever photos arrive (and they are taken in).
pub fn watch<T: 'static>(cx: &mut Context<T>) {
    let start = with(|store| {
        store.watchers.insert(cx.entity_id());
        (store.receiving.is_none() && !store.pending.is_empty()).then(|| store.results.clone())
    });
    if let Some(results) = start {
        let task = background::take_in(results, cx, |arrived| Some(with(|store| store.take_in(arrived))));
        with(|store| store.receiving = Some(task));
    }
}

/// Counts what arrived so far: a list sorted by what photos tell sorts
/// anew when it changed.
pub fn generation() -> u64 {
    with(|store| store.generation)
}

impl Store {
    /// A round of what was read: kept, and the views told; done when
    /// nothing is pending any more.
    fn take_in(&mut self, arrived: Vec<Outcome<PathBuf, Option<Photo>>>) -> TakenIn {
        let any = !arrived.is_empty();
        for outcome in arrived {
            if let Outcome::Done(path, photo) = outcome {
                let modified = self.pending.remove(&path).unwrap_or_default();
                write_known(|known| known.insert(path, (modified, photo.map(Arc::new))));
            }
        }
        if any {
            self.generation += 1;
        }
        let done = self.pending.is_empty();
        if done {
            self.receiving = None;
        }
        TakenIn { notify: if any { self.watchers.iter().copied().collect() } else { Vec::new() }, done }
    }
}

/// When a photo was taken, as seconds since 1970 – read as local time here.
pub fn timestamp(taken: Taken) -> Option<i64> {
    use chrono::TimeZone as _;
    let naive = chrono::NaiveDate::from_ymd_opt(i32::from(taken.year), u32::from(taken.month), u32::from(taken.day))?.and_hms_opt(
        u32::from(taken.hour),
        u32::from(taken.minute),
        u32::from(taken.second),
    )?;
    chrono::Local.from_local_datetime(&naive).earliest().map(|t| t.timestamp())
}

#[cfg(test)]
mod tests {
    use super::Line;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// The file wanted last is read first; wanted again a moment later it
    /// keeps its place, later it goes on top again – and is read once.
    #[test]
    fn the_line() {
        let start = Instant::now();
        let mut line = Line::default();
        line.want(Path::new("a.jpg"), start);
        line.want(Path::new("b.jpg"), start);
        line.want(Path::new("a.jpg"), start + Duration::from_millis(50));
        assert_eq!(line.stack.len(), 2, "a moment later: no second copy");
        line.want(Path::new("a.jpg"), start + Duration::from_secs(1));
        assert_eq!(line.pop(), Some(PathBuf::from("a.jpg")));
        assert_eq!(line.pop(), Some(PathBuf::from("b.jpg")));
        assert_eq!(line.pop(), None, "the older copy of a.jpg is skipped");
    }
}

#[cfg(test)]
mod store_tests {
    use gpui_kit::{Context, IntoElement, Render, TestAppContext, Window, div};
    use std::path::PathBuf;

    struct Probe {
        path: PathBuf,
        model: Option<String>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.model = super::get(&self.path, 0, cx).and_then(|p| p.camera.clone());
            div()
        }
    }

    /// Asked for, a photo is read on the threads and the view asking is
    /// drawn again with it (in a window never shown).
    #[gpui_kit::test]
    fn photos_arrive(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-photos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("foto.jpg");
        std::fs::write(&path, platzwart_core::photo::sample_jpeg("2024:05:01 09:00:00", "Pixel 8")).unwrap();
        cx.update(gpui_kit::init);
        let before = super::generation();
        let (probe, cx) = cx.add_window_view(|_, _| Probe { path: path.clone(), model: None });
        let mut model = None;
        for _ in 0..300 {
            cx.executor().advance_clock(crate::background::POLL);
            cx.run_until_parked();
            model = probe.read_with(cx, |p, _| p.model.clone());
            if model.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(model.as_deref(), Some("Pixel 8"));
        assert!(super::generation() > before);
        let taken = super::known(&path, 0).flatten().and_then(|p| p.taken).expect("the time taken");
        assert_eq!((taken.year, taken.month, taken.day, taken.hour), (2024, 5, 1, 9));
        assert!(super::timestamp(taken).is_some());
    }
}

/// How often a test has to let the clock go on for arrivals to be taken in.
#[cfg(test)]
pub fn tests_poll() -> Duration {
    crate::background::POLL
}
