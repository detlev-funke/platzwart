//! How the file lists show their entries: as a table ("Details") or as
//! large tiles with a picture of each file – a thumbnail from the system's
//! thumbnail cache (images, videos, PDFs, Office files …) or its icon – in
//! an adjustable size (also Ctrl + mouse wheel). The choice is remembered.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};

use gpui_kit::{Context, RenderImage, Task};

pub const MIN_SIZE: f32 = 64.0;
pub const MAX_SIZE: f32 = 320.0;
const DEFAULT_SIZE: f32 = 128.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub tiles: bool,
    /// Edge of a tile's picture in pixels at 100 % zoom.
    pub size: f32,
}

impl Default for View {
    fn default() -> Self {
        Self { tiles: false, size: DEFAULT_SIZE }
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
    let view = View { size: view.size.clamp(MIN_SIZE, MAX_SIZE).round(), ..view };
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
    format!("ansicht={}\nkachelgroesse={:.0}\n", if view.tiles { "kacheln" } else { "details" }, view.size)
}

fn parse(text: &str) -> View {
    let mut view = View::default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("ansicht", value)) => view.tiles = value.trim() == "kacheln",
            Some(("kachelgroesse", value)) => {
                view.size = value.trim().parse::<f32>().map_or(DEFAULT_SIZE, |s| s.clamp(MIN_SIZE, MAX_SIZE));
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
    pending: HashSet<PathBuf>,
    order: VecDeque<PathBuf>,
}

/// The size class (pixels) to fetch for a picture shown `pixels` large:
/// few classes, so the system's cache can serve them.
pub fn size_class(pixels: f32) -> u32 {
    [64, 96, 128, 192, 256, 384, 512].into_iter().find(|&class| class as f32 >= pixels).unwrap_or(512)
}

impl ThumbCache {
    pub fn shared() -> SharedThumbs {
        Rc::new(RefCell::new(Self::default()))
    }

    /// The picture of `path` known so far (perhaps smaller than wanted);
    /// fetches it at `size` in the background when missing, too small or
    /// older than the file (the view is notified when it arrives).
    pub fn get<T: 'static>(this: &SharedThumbs, path: &Path, size: u32, modified: i64, cx: &mut Context<T>) -> Option<Arc<RenderImage>> {
        let mut cache = this.borrow_mut();
        let known = cache.pictures.get(path);
        let current = known.is_some_and(|p| p.size >= size && p.modified == modified);
        let image = known.and_then(|p| p.image.clone());
        if !current && cache.pending.insert(path.to_path_buf()) {
            let (cache, path) = (this.clone(), path.to_path_buf());
            let fetch = cx.background_executor().spawn({
                let path = path.clone();
                async move { platzwart_shell::thumbnail(&path, size, false) }
            });
            let task: Task<()> = cx.spawn(async move |view, cx| {
                let image = fetch.await.map(crate::icons::to_image);
                cache.borrow_mut().store(path, Picture { size, modified, image });
                view.update(cx, |_, cx| cx.notify()).ok();
            });
            task.detach();
        }
        image
    }

    fn store(&mut self, path: PathBuf, picture: Picture) {
        self.pending.remove(&path);
        if self.pictures.insert(path.clone(), picture).is_none() {
            self.order.push_back(path);
        }
        while self.order.len() > KEEP {
            if let Some(old) = self.order.pop_front() {
                self.pictures.remove(&old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{View, parse, size_class, text};

    #[test]
    fn settings_and_sizes() {
        let view = View { tiles: true, size: 200. };
        assert_eq!(parse(&text(view)), view);
        assert_eq!(parse("kachelgroesse=9999\n").size, super::MAX_SIZE);
        assert_eq!(parse(""), View::default());
        assert_eq!((size_class(50.), size_class(128.), size_class(129.), size_class(5000.)), (64, 128, 192, 512));
    }
}
