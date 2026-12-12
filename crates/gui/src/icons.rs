//! System file icons (Windows shell; on Linux the icon theme; on macOS
//! the Finder's), cached.
//! Each is fetched on a thread the first time it is wanted – by extension,
//! the folder's, or one that belongs to one file (exe, lnk, ico, drives …):
//! the shell may load icon handlers, a file's own is read from disk.
//! Meanwhile, and where no system icon is available, the views show
//! Lucide symbols.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{Context, RenderImage, Task};
use platzwart_core::{NodeId, NodeKind, TreeView};
use platzwart_shell::IconSize;

use crate::model;

pub type SharedIcons = Rc<RefCell<IconCache>>;

/// What an icon is kept by.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    /// A file's or a drive's own.
    Path(PathBuf),
    /// Every file's with this extension.
    Extension(String),
    /// A folder's, open or not.
    Folder(bool),
}

#[derive(Default)]
pub struct IconCache {
    known: HashMap<Key, Option<Arc<RenderImage>>>,
    /// Being fetched.
    pending: HashSet<Key>,
}

pub fn to_image(icon: platzwart_shell::Icon) -> Arc<RenderImage> {
    // gpui wants BGRA.
    let mut bytes = icon.rgba;
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(icon.width, icon.height, bytes).expect("size matches");
    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buffer)]))
}

impl IconCache {
    pub fn shared() -> SharedIcons {
        Rc::new(RefCell::new(Self::default()))
    }

    /// The icon kept by `key` if known; otherwise it is fetched on a
    /// thread and `None` given for now – the view asking is drawn again
    /// when it comes.
    fn icon<T: 'static>(this: &SharedIcons, key: Key, cx: &mut Context<T>) -> Option<Arc<RenderImage>> {
        let mut cache = this.borrow_mut();
        if let Some(icon) = cache.known.get(&key) {
            return icon.clone();
        }
        if cache.pending.insert(key.clone()) {
            let cache = this.clone();
            let fetch = cx.background_executor().spawn({
                let key = key.clone();
                async move {
                    match &key {
                        Key::Path(path) => platzwart_shell::icon_for_path(path, IconSize::Small),
                        Key::Extension(ext) => platzwart_shell::icon_for_extension(ext, IconSize::Small),
                        Key::Folder(open) => platzwart_shell::folder_icon(IconSize::Small, *open),
                    }
                }
            });
            let task: Task<()> = cx.spawn(async move |view, cx| {
                let icon = fetch.await.map(to_image);
                let mut c = cache.borrow_mut();
                c.pending.remove(&key);
                c.known.insert(key, icon);
                drop(c);
                view.update(cx, |_, cx| cx.notify()).ok();
            });
            task.detach();
        }
        None
    }

    /// A path's own icon if already known; otherwise starts fetching it and
    /// returns `None` for now (the view is notified when it arrives).
    pub fn path_icon<T: 'static>(
        this: &SharedIcons,
        path: &Path,
        cx: &mut Context<T>,
    ) -> Option<Arc<RenderImage>> {
        Self::icon(this, Key::Path(path.to_path_buf()), cx)
    }

    /// The system icon for the file at `path` (not looked up in the tree):
    /// by its extension, or its own where it has one (`.exe`, `.lnk` …).
    pub fn for_file<T: 'static>(this: &SharedIcons, path: &Path, cx: &mut Context<T>) -> Option<Arc<RenderImage>> {
        let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
        let by_extension = |cx: &mut Context<T>| Self::icon(this, Key::Extension(model::extension(&name).unwrap_or_default()), cx);
        if platzwart_shell::needs_own_icon(path) {
            Self::path_icon(this, path, cx).or_else(|| by_extension(cx))
        } else {
            by_extension(cx)
        }
    }

    /// The system icon for a tree entry, if there is one (yet).
    pub fn for_node<T: 'static>(
        this: &SharedIcons,
        tree: &TreeView,
        id: NodeId,
        expanded: bool,
        cx: &mut Context<T>,
    ) -> Option<Arc<RenderImage>> {
        let node = tree.node(id);
        // The network, its computers and shares: Platzwart's own icons.
        if id == tree.root() || tree.network_depth(id).is_some_and(|depth| depth <= 2) {
            return None;
        }
        if node.parent == tree.root() {
            // Drive icons depend on the drive.
            return Self::path_icon(this, &tree.path(id), cx);
        }
        match node.kind {
            // An app on macOS is a folder that shows as one, with its icon.
            NodeKind::Dir if cfg!(target_os = "macos") && platzwart_shell::needs_own_icon(Path::new(tree.name(id))) => {
                Self::path_icon(this, &tree.path(id), cx).or_else(|| Self::icon(this, Key::Folder(expanded), cx))
            }
            NodeKind::Dir => Self::icon(this, Key::Folder(expanded), cx),
            NodeKind::Link => None,
            NodeKind::File => {
                let name = tree.name(id);
                let path = tree.path(id);
                let by_extension = |cx: &mut Context<T>| Self::icon(this, Key::Extension(model::extension(name).unwrap_or_default()), cx);
                if platzwart_shell::needs_own_icon(&path) {
                    Self::path_icon(this, &path, cx).or_else(|| by_extension(cx))
                } else {
                    by_extension(cx)
                }
            }
        }
    }
}

/// An `img` element for a system icon, or the Lucide fallback.
pub fn icon_element(
    image: Option<Arc<RenderImage>>,
    fallback: gpui_kit::assets::IconName,
    color: gpui_kit::Hsla,
) -> gpui_kit::AnyElement {
    use gpui_kit::component::{Icon, Sizable as _};
    use gpui_kit::{IntoElement as _, Styled as _, img, px};
    match image {
        Some(image) => img(image).size(px(16.)).flex_shrink_0().into_any_element(),
        None => Icon::new(fallback).small().text_color(color).into_any_element(),
    }
}


#[cfg(test)]
mod tests {
    use super::{IconCache, Key};
    use gpui_kit::AppContext as _;

    struct Asking;

    /// An icon by extension and the folder's are fetched on a thread, like
    /// a file's own: none at first, then kept.
    #[gpui_kit::test]
    fn icons_are_fetched_on_a_thread(cx: &mut gpui_kit::TestAppContext) {
        let icons = IconCache::shared();
        let cx = cx.add_empty_window();
        let view = cx.update(|_, cx| cx.new(|_| Asking));
        for key in [Key::Extension("txt".into()), Key::Folder(false)] {
            let first = view.update(cx, |_, cx| IconCache::icon(&icons, key.clone(), cx));
            assert!(first.is_none() && icons.borrow().pending.contains(&key), "not yet: {key:?} fetched on a thread");
            cx.run_until_parked();
            assert!(icons.borrow().known.contains_key(&key) && icons.borrow().pending.is_empty(), "then kept: {key:?}");
        }
    }
}
