//! How the file lists show their entries: as a table ("Details") or as
//! large tiles with a picture of each file – a thumbnail from the system's
//! thumbnail cache (images, videos, PDFs, Office files …) or its icon – in
//! an adjustable size (also Ctrl + mouse wheel): the share of the list's
//! width a tile takes, up to 100 % (one tile across). The choice is
//! remembered.
//!
//! The pictures are fetched on threads of their own, the files wanted last
//! first: the tiles in view come before those scrolled past, and the
//! fetching (which may take long per file) never holds up gpui's own
//! background work – scrolling waits on that.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{Context, EntityId, RenderImage, Task};

/// The smallest share of the width a tile takes, in percent.
pub const MIN_SHARE: f32 = 3.0;
/// One tile across the whole width.
pub const MAX_SHARE: f32 = 100.0;
const DEFAULT_SHARE: f32 = 15.0;
/// A tile's picture is never smaller than this (pixels at 100 % zoom).
pub const MIN_EDGE: f32 = 48.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub tiles: bool,
    /// The share of the list's width a tile takes, in percent: 50 is two
    /// tiles a row, 100 one.
    pub share: f32,
}

impl Default for View {
    fn default() -> Self {
        Self { tiles: false, share: DEFAULT_SHARE }
    }
}

impl View {
    /// Larger (`steps` > 0) or smaller by wheel steps: a fifth each, so
    /// small tiles change as noticeably as large ones.
    pub fn scaled(self, steps: f32) -> Self {
        Self { share: (self.share * 1.2f32.powf(steps)).clamp(MIN_SHARE, MAX_SHARE), ..self }
    }

    /// The edge of a tile's picture in a list `width` wide, with `pad`
    /// around each picture and `gap` between tiles (all in pixels).
    pub fn edge(self, width: f32, pad: f32, gap: f32, min_edge: f32) -> f32 {
        // The tiles of a row share its width with the gaps between them.
        let row = (width - 2. * pad + gap).max(0.);
        let tile = row * self.share / 100. - gap;
        (tile - 2. * pad).max(min_edge).min((width - 4. * pad).max(min_edge))
    }
}

static VIEW: LazyLock<Mutex<View>> = LazyLock::new(|| {
    let text = if cfg!(test) { None } else { settings_file().and_then(|f| std::fs::read_to_string(f).ok()) };
    Mutex::new(text.map(|t| parse(&t)).unwrap_or_default())
});

pub fn view() -> View {
    VIEW.lock().map(|v| *v).unwrap_or_default()
}

/// Changes the view of all file lists and remembers it.
pub fn set_view(view: View) {
    let view = View { share: view.share.clamp(MIN_SHARE, MAX_SHARE), ..view };
    if let Ok(mut current) = VIEW.lock() {
        *current = view;
    }
    let Some(file) = settings_file().filter(|_| !cfg!(test)) else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, text(view));
}

fn settings_file() -> Option<PathBuf> {
    platzwart_core::browse::config_dir().map(|d| d.join("ansicht.txt"))
}

fn text(view: View) -> String {
    format!("ansicht={}\nkachelanteil={:.1}\n", if view.tiles { "kacheln" } else { "details" }, view.share)
}

fn parse(text: &str) -> View {
    let mut view = View::default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("ansicht", value)) => view.tiles = value.trim() == "kacheln",
            Some(("kachelanteil", value)) => {
                view.share = value.trim().parse::<f32>().map_or(DEFAULT_SHARE, |s| s.clamp(MIN_SHARE, MAX_SHARE));
            }
            // Earlier a size in pixels: about its share of a list 1000 pixels wide.
            Some(("kachelgroesse", value)) => {
                if let Ok(pixels) = value.trim().parse::<f32>() {
                    view.share = (pixels / 10.).clamp(MIN_SHARE, MAX_SHARE);
                }
            }
            _ => {}
        }
    }
    view
}

// ----------------------------------------------------------------------------
// Pictures

pub type SharedThumbs = Rc<RefCell<ThumbCache>>;

/// Pictures kept at most; the oldest are forgotten first.
const KEEP: usize = 3000;
/// Threads fetching pictures.
const FETCHERS: usize = 3;
/// A file not wanted again (not drawn) for this long is not fetched any
/// more: it scrolled out of view. Drawn again, it is wanted again.
const STALE: Duration = Duration::from_secs(3);
/// While pictures are coming, they are taken in this often.
const POLL: Duration = Duration::from_millis(25);

struct Picture {
    /// The size class it was fetched for.
    size: u32,
    /// The file's modification time then: a changed file is fetched again.
    modified: i64,
    image: Option<Arc<RenderImage>>,
}

/// The pictures of files fetched so far, by path.
#[derive(Default)]
pub struct ThumbCache {
    pictures: HashMap<PathBuf, Picture>,
    /// Asked for, not there yet: the size and the file's modification time.
    pending: HashMap<PathBuf, (u32, i64)>,
    order: VecDeque<PathBuf>,
    /// The views that asked: told when pictures arrive.
    watchers: HashSet<EntityId>,
    fetcher: Option<Fetcher>,
    results: Option<async_channel::Receiver<Done>>,
    /// Takes the pictures in while some are pending (then it ends).
    receiving: Option<Task<()>>,
}

/// The size class (pixels) to fetch for a picture shown `pixels` large:
/// few classes, so the system's cache can serve them.
pub fn size_class(pixels: f32) -> u32 {
    [64, 96, 128, 192, 256, 384, 512, 768, 1024, 1600, 2560].into_iter().find(|&class| class as f32 >= pixels).unwrap_or(2560)
}

impl ThumbCache {
    pub fn shared() -> SharedThumbs {
        Rc::new(RefCell::new(Self::default()))
    }

    /// The picture of `path` known so far (perhaps smaller than wanted);
    /// wants it at `size` when missing, too small or older than the file
    /// (the view is notified when it arrives). Asked again while it is
    /// coming, it is wanted anew – so what is drawn now comes first.
    pub fn get<T: 'static>(this: &SharedThumbs, path: &Path, size: u32, modified: i64, cx: &mut Context<T>) -> Option<Arc<RenderImage>> {
        let mut cache = this.borrow_mut();
        let known = cache.pictures.get(path);
        let current = known.is_some_and(|p| p.size >= size && p.modified == modified);
        let image = known.and_then(|p| p.image.clone());
        if !current {
            cache.watchers.insert(cx.entity_id());
            if cache.fetcher.is_none() {
                let (fetcher, results) = Fetcher::start();
                cache.fetcher = Some(fetcher);
                cache.results = Some(results);
            }
            let size = cache.pending.get(path).map_or(size, |&(asked, _)| asked.max(size));
            cache.pending.insert(path.to_path_buf(), (size, modified));
            if let Some(fetcher) = &cache.fetcher {
                fetcher.want(path, size);
            }
            if cache.receiving.is_none()
                && let Some(results) = cache.results.clone()
            {
                cache.receiving = Some(receive(Rc::downgrade(this), results, cx));
            }
        }
        image
    }

    /// A fetch came back: stored, unless it was given up (the file was
    /// not in view any more) – then it is just no longer pending.
    fn arrived(&mut self, done: Done) {
        let Some((asked, modified)) = self.pending.remove(&done.path) else { return };
        let Some(image) = done.image else { return };
        if done.size < asked {
            // Wanted larger meanwhile: still coming.
            self.pending.insert(done.path.clone(), (asked, modified));
        }
        let picture = Picture { size: done.size, modified, image: image.map(crate::icons::to_image) };
        if self.pictures.insert(done.path.clone(), picture).is_none() {
            self.order.push_back(done.path);
        }
        while self.order.len() > KEEP {
            if let Some(old) = self.order.pop_front() {
                self.pictures.remove(&old);
            }
        }
    }
}

/// Takes the fetched pictures in as they come (looking every [`POLL`] –
/// the fetching threads do not wake the app) and tells the views; ends
/// when nothing is pending any more.
fn receive<T: 'static>(cache: Weak<RefCell<ThumbCache>>, results: async_channel::Receiver<Done>, cx: &mut Context<T>) -> Task<()> {
    cx.spawn(async move |_, cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let Some(cache) = cache.upgrade() else { return };
            let (watchers, done) = {
                let mut cache = cache.borrow_mut();
                let mut arrived = false;
                while let Ok(done) = results.try_recv() {
                    cache.arrived(done);
                    arrived = true;
                }
                let done = cache.pending.is_empty();
                if done {
                    cache.receiving = None;
                }
                let watchers: Vec<EntityId> = if arrived { cache.watchers.iter().copied().collect() } else { Vec::new() };
                (watchers, done)
            };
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

/// A file's picture as fetched: `image` is `None` when it was given up
/// (not wanted for a while), `Some(None)` when the file has none.
struct Done {
    path: PathBuf,
    size: u32,
    image: Option<Option<platzwart_shell::Icon>>,
}

/// What the fetchers are asked for: by path, the size and when it was
/// last wanted.
#[derive(Default)]
struct Wishes {
    by_path: HashMap<PathBuf, (u32, Instant)>,
    /// Being fetched now, at this size: not wanted again meanwhile.
    working: HashMap<PathBuf, u32>,
    stopped: bool,
}

impl Wishes {
    /// The next file to fetch – the one wanted last – and those given up.
    fn next(&mut self, now: Instant) -> (Option<(PathBuf, u32)>, Vec<PathBuf>) {
        let stale: Vec<PathBuf> =
            self.by_path.iter().filter(|(_, (_, at))| now.saturating_duration_since(*at) > STALE).map(|(p, _)| p.clone()).collect();
        for path in &stale {
            self.by_path.remove(path);
        }
        let newest = self.by_path.iter().max_by_key(|(_, (_, at))| *at).map(|(p, (size, _))| (p.clone(), *size));
        if let Some((path, size)) = &newest {
            self.by_path.remove(path);
            self.working.insert(path.clone(), *size);
        }
        (newest, stale)
    }

    /// `path` is wanted (again) at `size` – unless it is being fetched so large.
    fn want(&mut self, path: &Path, size: u32, now: Instant) {
        if self.working.get(path).is_some_and(|&working| working >= size) {
            return;
        }
        let entry = self.by_path.entry(path.to_path_buf()).or_insert((size, now));
        *entry = (entry.0.max(size), now);
    }
}

/// The threads fetching pictures; they end when it is dropped.
struct Fetcher {
    wishes: Arc<(Mutex<Wishes>, Condvar)>,
}

impl Fetcher {
    fn start() -> (Self, async_channel::Receiver<Done>) {
        let wishes: Arc<(Mutex<Wishes>, Condvar)> = Arc::default();
        let (sender, results) = async_channel::unbounded();
        for n in 0..FETCHERS {
            let (wishes, sender) = (wishes.clone(), sender.clone());
            let _ = std::thread::Builder::new().name(format!("thumbnails-{n}")).spawn(move || fetch(&wishes, &sender));
        }
        (Self { wishes }, results)
    }

    fn want(&self, path: &Path, size: u32) {
        let (lock, ready) = &*self.wishes;
        if let Ok(mut wishes) = lock.lock() {
            wishes.want(path, size, Instant::now());
            ready.notify_one();
        }
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        let (lock, ready) = &*self.wishes;
        if let Ok(mut wishes) = lock.lock() {
            wishes.stopped = true;
        }
        ready.notify_all();
    }
}

/// One fetching thread: the file wanted last, again and again.
fn fetch(wishes: &(Mutex<Wishes>, Condvar), results: &async_channel::Sender<Done>) {
    let (lock, ready) = wishes;
    loop {
        let (next, given_up) = {
            let Ok(mut wishes) = lock.lock() else { return };
            loop {
                if wishes.stopped {
                    return;
                }
                let (next, given_up) = wishes.next(Instant::now());
                if next.is_some() || !given_up.is_empty() {
                    break (next, given_up);
                }
                // Nothing to do: wait (now and then looking for wishes gone stale).
                wishes = match ready.wait_timeout(wishes, STALE) {
                    Ok((wishes, _)) => wishes,
                    Err(_) => return,
                };
            }
        };
        for path in given_up {
            if results.send_blocking(Done { path, size: 0, image: None }).is_err() {
                return;
            }
        }
        if let Some((path, size)) = next {
            let image = platzwart_shell::thumbnail(&path, size, false);
            if let Ok(mut wishes) = lock.lock() {
                wishes.working.remove(&path);
            }
            if results.send_blocking(Done { path, size, image: Some(image) }).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{STALE, View, Wishes, parse, size_class, text};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    #[test]
    fn settings_and_sizes() {
        let view = View { tiles: true, share: 25. };
        assert_eq!(parse(&text(view)), view);
        assert_eq!(parse("kachelanteil=9999\n").share, super::MAX_SHARE);
        assert_eq!(parse(""), View::default());
        // The earlier size in pixels becomes a share.
        assert_eq!(parse("kachelgroesse=200\n").share, 20.);
        assert_eq!((size_class(50.), size_class(128.), size_class(129.), size_class(5000.)), (64, 128, 192, 2560));
    }

    /// 50 % is two tiles a row, 100 % one across the width; never smaller
    /// than the least edge; the wheel scales by a fifth.
    #[test]
    fn shares_of_the_width() {
        let (width, pad, gap) = (1000., 10., 6.);
        let columns = |share: f32| {
            let edge = View { tiles: true, share }.edge(width, pad, gap, 48.);
            ((width - 2. * pad + gap) / (edge + 2. * pad + gap)).floor()
        };
        assert_eq!(columns(50.), 2.);
        assert_eq!(columns(100.), 1.);
        assert_eq!(columns(25.), 4.);
        assert_eq!(View { tiles: true, share: 100. }.edge(width, pad, gap, 48.), width - 4. * pad);
        assert_eq!(View { tiles: true, share: 3. }.edge(width, pad, gap, 48.), 48.);
        let bigger = View { tiles: true, share: 10. }.scaled(1.);
        assert!((bigger.share - 12.).abs() < 0.01);
        assert_eq!(View { tiles: true, share: 90. }.scaled(3.).share, 100.);
    }

    /// The file wanted last is fetched first; one not wanted for a while
    /// is given up.
    #[test]
    fn newest_wish_first() {
        let start = Instant::now();
        let mut wishes = Wishes::default();
        let at = |ms: u64| start + Duration::from_millis(ms);
        wishes.by_path.insert(PathBuf::from("alt.jpg"), (128, at(0)));
        wishes.by_path.insert(PathBuf::from("mitte.jpg"), (128, at(10)));
        wishes.by_path.insert(PathBuf::from("neu.jpg"), (256, at(20)));
        let (next, given_up) = wishes.next(at(30));
        assert_eq!(next, Some((PathBuf::from("neu.jpg"), 256)));
        assert!(given_up.is_empty());
        // Being fetched: wanted again (drawn again) it does not come twice,
        // wanted larger it does.
        wishes.want(std::path::Path::new("neu.jpg"), 256, at(31));
        assert!(!wishes.by_path.contains_key(&PathBuf::from("neu.jpg")));
        wishes.want(std::path::Path::new("neu.jpg"), 512, at(32));
        assert_eq!(wishes.by_path[&PathBuf::from("neu.jpg")].0, 512);
        wishes.by_path.remove(&PathBuf::from("neu.jpg"));
        // Much later: the rest has scrolled away.
        let (next, mut given_up) = wishes.next(at(30) + STALE + Duration::from_secs(1));
        given_up.sort();
        assert_eq!((next, given_up), (None, vec![PathBuf::from("alt.jpg"), PathBuf::from("mitte.jpg")]));
    }
}

#[cfg(all(test, windows))]
mod fetch_tests {
    use super::{SharedThumbs, ThumbCache};
    use gpui_kit::{Context, IntoElement, Render, TestAppContext, Window, div};
    use std::path::PathBuf;

    struct Probe {
        thumbs: SharedThumbs,
        path: PathBuf,
        got: Option<(u32, u32)>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.got = ThumbCache::get(&self.thumbs, &self.path, 64, 0, cx).map(|image| {
                let size = image.size(0);
                (size.width.0 as u32, size.height.0 as u32)
            });
            div()
        }
    }

    /// A picture asked for comes from the fetching threads, and the view
    /// asking is drawn again with it (in a window never shown).
    #[gpui_kit::test]
    fn pictures_arrive_from_the_fetchers(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("platzwart-fetch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A 64 × 32 BMP, 24 bit, one colour.
        let (width, height) = (64u32, 32u32);
        let row = (width * 3).div_ceil(4) * 4;
        let mut bmp = Vec::new();
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&(54 + row * height).to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&(width as i32).to_le_bytes());
        bmp.extend_from_slice(&(height as i32).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 24]);
        bmp.resize(bmp.len() + (row * height) as usize, 200);
        let path = dir.join("bild.bmp");
        std::fs::write(&path, &bmp).unwrap();

        cx.update(gpui_kit::init);
        let thumbs = ThumbCache::shared();
        let (probe, cx) = cx.add_window_view(|_, _| Probe { thumbs: thumbs.clone(), path: path.clone(), got: None });
        let mut got = None;
        for _ in 0..300 {
            cx.executor().advance_clock(super::POLL);
            cx.run_until_parked();
            got = probe.read_with(cx, |p, _| p.got);
            if got.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::remove_dir_all(&dir).ok();
        let (w, h) = got.expect("the picture arrived and the view was drawn with it");
        assert!(w > h, "{w}×{h}: the picture, not an icon");
    }
}
