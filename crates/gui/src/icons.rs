//! System file icons (Windows shell; on Linux the icon theme), cached.
//! Icons by extension are cheap and fetched on first use; icons that belong
//! to one file (exe, lnk, ico, drives …) are fetched in the background. Where no system icon is available the
//! views fall back to Lucide symbols.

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

#[derive(Default)]
pub struct IconCache {
    by_extension: HashMap<String, Option<Arc<RenderImage>>>,
    by_path: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    folder: [Option<Option<Arc<RenderImage>>>; 2],
    pending: HashSet<PathBuf>,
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

    pub fn folder(&mut self, open: bool) -> Option<Arc<RenderImage>> {
        self.folder[open as usize]
            .get_or_insert_with(|| platzwart_shell::folder_icon(IconSize::Small, open).map(to_image))
            .clone()
    }

    fn extension(&mut self, ext: &str) -> Option<Arc<RenderImage>> {
        self.by_extension
            .entry(ext.to_string())
            .or_insert_with(|| platzwart_shell::icon_for_extension(ext, IconSize::Small).map(to_image))
            .clone()
    }

    /// A path's own icon if already known; otherwise starts fetching it and
    /// returns `None` for now (`refresh` is notified when it arrives).
    pub fn path_icon<T: 'static>(
        this: &SharedIcons,
        path: &Path,
        cx: &mut Context<T>,
    ) -> Option<Arc<RenderImage>> {
        let mut cache = this.borrow_mut();
        if let Some(icon) = cache.by_path.get(path) {
            return icon.clone();
        }
        if cache.pending.insert(path.to_path_buf()) {
            let (cache, path) = (this.clone(), path.to_path_buf());
            let fetch = cx.background_executor().spawn({
                let path = path.clone();
                async move { platzwart_shell::icon_for_path(&path, IconSize::Small) }
            });
            let task: Task<()> = cx.spawn(async move |view, cx| {
                let icon = fetch.await.map(to_image);
                let mut c = cache.borrow_mut();
                c.pending.remove(&path);
                c.by_path.insert(path, icon);
                drop(c);
                view.update(cx, |_, cx| cx.notify()).ok();
            });
            task.detach();
        }
        None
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
            NodeKind::Dir => this.borrow_mut().folder(expanded),
            NodeKind::Link => None,
            NodeKind::File => {
                let name = tree.name(id);
                let path = tree.path(id);
                if platzwart_shell::needs_own_icon(&path) {
                    Self::path_icon(this, &path, cx).or_else(|| {
                        let ext = model::extension(name).unwrap_or_default();
                        this.borrow_mut().extension(&ext)
                    })
                } else {
                    let ext = model::extension(name).unwrap_or_default();
                    this.borrow_mut().extension(&ext)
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

