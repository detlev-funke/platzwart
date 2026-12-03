//! What photos tell about themselves (EXIF) for the lists and the preview:
//! read on two threads of their own – the file wanted last first, so what
//! is in view comes first –, kept by path (read again when the file
//! changed), taken in every 25 ms while some are coming. One store per
//! thread (the app's).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{Context, EntityId, Task};
use platzwart_core::photo::{self, Photo, Taken};

/// Threads reading photos.
const READERS: usize = 2;
/// While some are coming, they are taken in this often.
const POLL: Duration = Duration::from_millis(25);
/// A file wanted again within this time keeps its place in the line.
const AGAIN: Duration = Duration::from_millis(200);

struct Store {
    /// By path: the file's modification time when read, and what it told.
    known: HashMap<PathBuf, (i64, Option<Arc<Photo>>)>,
    /// Asked for: the file's modification time then.
    pending: HashMap<PathBuf, i64>,
    /// The views that asked: told when something arrives.
    watchers: HashSet<EntityId>,
    /// Counts the arrivals: lists sorted by what photos tell sort anew.
    generation: u64,
    line: Arc<(Mutex<Line>, Condvar)>,
    results: async_channel::Receiver<(PathBuf, Option<Photo>)>,
    receiving: Option<Task<()>>,
}

/// The files to read: a stack, the one wanted last on top.
#[derive(Default)]
struct Line {
    stack: Vec<PathBuf>,
    /// In the line, and when last put on top.
    queued: HashMap<PathBuf, Instant>,
    stopped: bool,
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
    fn next(&mut self) -> Option<PathBuf> {
        while let Some(path) = self.stack.pop() {
            if self.queued.remove(&path).is_some() {
                return Some(path);
            }
        }
        None
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let (lock, ready) = &*self.line;
        if let Ok(mut line) = lock.lock() {
            line.stopped = true;
        }
        ready.notify_all();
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
    let line: Arc<(Mutex<Line>, Condvar)> = Arc::default();
    let (sender, results) = async_channel::unbounded();
    for n in 0..READERS {
        let (line, sender) = (line.clone(), sender.clone());
        let _ = std::thread::Builder::new().name(format!("photos-{n}")).spawn(move || read(&line, &sender));
    }
    Store { known: HashMap::new(), pending: HashMap::new(), watchers: HashSet::new(), generation: 0, line, results, receiving: None }
}

/// One reading thread.
fn read(line: &(Mutex<Line>, Condvar), results: &async_channel::Sender<(PathBuf, Option<Photo>)>) {
    let (lock, ready) = line;
    loop {
        let path = {
            let Ok(mut line) = lock.lock() else { return };
            loop {
                if line.stopped {
                    return;
                }
                if let Some(path) = line.next() {
                    break path;
                }
                line = match ready.wait(line) {
                    Ok(line) => line,
                    Err(_) => return,
                };
            }
        };
        let photo = photo::read(&path);
        if results.send_blocking((path, photo)).is_err() {
            return;
        }
    }
}

/// What the photo at `path` tells, if read already (`Some(None)`: nothing).
pub fn known(path: &Path, modified: i64) -> Option<Option<Arc<Photo>>> {
    with(|store| store.known.get(path).filter(|(m, _)| *m == modified).map(|(_, photo)| photo.clone()))
}

/// Wants the photo at `path` read, unless known already (or no photo).
pub fn want(path: &Path, modified: i64) {
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    if !photo::is_photo(&name) {
        return;
    }
    with(|store| {
        if store.known.get(path).is_some_and(|(m, _)| *m == modified) {
            return;
        }
        store.pending.insert(path.to_path_buf(), modified);
        let (lock, ready) = &*store.line;
        if let Ok(mut line) = lock.lock() {
            line.want(path, Instant::now());
            ready.notify_one();
        }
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
        let task = receive(results, cx);
        with(|store| store.receiving = Some(task));
    }
}

/// Counts what arrived so far: a list sorted by what photos tell sorts
/// anew when it changed.
pub fn generation() -> u64 {
    with(|store| store.generation)
}

/// Takes what was read in, every [`POLL`], and tells the views; ends when
/// nothing is pending any more.
fn receive<T: 'static>(results: async_channel::Receiver<(PathBuf, Option<Photo>)>, cx: &mut Context<T>) -> Task<()> {
    cx.spawn(async move |_, cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let (watchers, done) = with(|store| {
                let mut arrived = false;
                while let Ok((path, photo)) = results.try_recv() {
                    let modified = store.pending.remove(&path).unwrap_or_default();
                    store.known.insert(path, (modified, photo.map(Arc::new)));
                    arrived = true;
                }
                if arrived {
                    store.generation += 1;
                }
                let done = store.pending.is_empty();
                if done {
                    store.receiving = None;
                }
                (if arrived { store.watchers.iter().copied().collect::<Vec<_>>() } else { Vec::new() }, done)
            });
            cx.update(|cx| {
                for view in watchers {
                    cx.notify(view);
                }
            });
            if done {
                return;
            }
        }
    })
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
        assert_eq!(line.next(), Some(PathBuf::from("a.jpg")));
        assert_eq!(line.next(), Some(PathBuf::from("b.jpg")));
        assert_eq!(line.next(), None, "the older copy of a.jpg is skipped");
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
            cx.executor().advance_clock(super::POLL);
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
    POLL
}
