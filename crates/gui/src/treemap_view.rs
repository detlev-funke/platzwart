//! Treemap of the selected folder: directories as framed boxes with a title
//! strip, files as tiles coloured by extension. Follows the live scan.
//!
//! - Hover shows path and size below the map.
//! - Click selects the entry in the Files panel.
//! - Double-click on a directory zooms into it; right-click or ↑ zooms out.
//! - While searching only the matches are drawn, by their sizes.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use platzwart_core::tree::NO_NODE;
use platzwart_core::treemap::{self, LayoutOptions, Rect, Tile};
use platzwart_core::{LensId, NodeId, NodeKind, TreeView, format};

use crate::model::{Matches, SharedTree};

const LABEL_SIZE: f32 = 12.0;
const LINE_HEIGHT: f32 = 15.0;

pub enum TreemapEvent {
    /// The user clicked an entry.
    Select(NodeId),
    /// The map now shows this directory.
    Zoom(NodeId),
}

impl EventEmitter<TreemapEvent> for TreemapView {}
dock_panel!(TreemapView, "treemap", tr!("Treemap"));

impl Focusable for TreemapView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The size shown for `id`: while searching, of the matches.
fn size_shown(tree: &TreeView, id: NodeId, matches: Option<&Matches>) -> u64 {
    matches.map_or(tree.node(id).size, |m| m.only().size(tree, id))
}

pub struct TreemapView {
    tree: Option<SharedTree>,
    /// While searching: only these are drawn.
    matches: Option<Matches>,
    root: NodeId,
    hovered: Option<NodeId>,
    selected: Option<NodeId>,
    layout: Rc<RefCell<LayoutCache>>,
    focus: FocusHandle,
}

/// What the tiles were laid out for: index and lens, its version, root,
/// bounds, the matches.
type LayoutKey = ((usize, LensId), u64, NodeId, [i32; 4], usize);

/// From how many entries below the folder shown a thread lays it out:
/// sorting each folder's entries and placing them all would hold the
/// window – each time the tree changes, during a scan many times a second.
const THREAD_FROM: u64 = 20_000;

/// Tiles in window coordinates, recomputed only when the tree grew or root
/// or bounds changed.
struct LayoutCache {
    key: Option<LayoutKey>,
    tiles: Vec<Tile>,
    /// A thread laying out anew – meanwhile the tiles as they were; one at
    /// a time (what changed meanwhile is laid out once it is done).
    laying_out: Option<Task<()>>,
    thread_from: u64,
    /// How often a thread laid them out (tests).
    #[cfg(test)]
    thread_layouts: usize,
}

impl Default for LayoutCache {
    fn default() -> Self {
        Self {
            key: None,
            tiles: Vec::new(),
            laying_out: None,
            thread_from: THREAD_FROM,
            #[cfg(test)]
            thread_layouts: 0,
        }
    }
}

impl LayoutCache {
    /// Lays the tiles out for `bounds` if anything changed – a big folder
    /// on a thread, `view` drawn again when they come.
    fn ensure(
        this: &Rc<RefCell<Self>>,
        tree: &SharedTree,
        root: NodeId,
        bounds: Rect,
        matches: Option<&Matches>,
        view: &WeakEntity<TreemapView>,
        cx: &mut App,
    ) {
        let mut cache = this.borrow_mut();
        let t = tree.borrow();
        let key = (
            tree.key(),
            t.version(),
            root,
            [bounds.x, bounds.y, bounds.w, bounds.h].map(|v| v.round() as i32),
            matches.map_or(0, Matches::key),
        );
        if cache.key == Some(key) {
            return;
        }
        // Tiles of another tree mean nothing in this one.
        if cache.key.is_some_and(|(tree_key, ..)| tree_key != tree.key()) {
            cache.tiles.clear();
            cache.key = None;
            cache.laying_out = None;
        }
        let node = t.node(root);
        if node.files + node.dirs < cache.thread_from {
            cache.laying_out = None;
            cache.tiles = treemap::layout_only(&t, root, bounds, &LayoutOptions::default(), matches.map(Matches::only));
            cache.key = Some(key);
            return;
        }
        if cache.laying_out.is_some() {
            return;
        }
        let (handle, matches) = (tree.handle(), matches.cloned());
        let work = cx.background_executor().spawn(async move {
            treemap::layout_only(&handle.view(), root, bounds, &LayoutOptions::default(), matches.as_ref().map(Matches::only))
        });
        let (cache_again, view) = (Rc::downgrade(this), view.clone());
        cache.laying_out = Some(cx.spawn(async move |cx| {
            let tiles = work.await;
            let Some(cache) = cache_again.upgrade() else { return };
            {
                let mut cache = cache.borrow_mut();
                cache.laying_out = None;
                cache.tiles = tiles;
                cache.key = Some(key);
                #[cfg(test)]
                {
                    cache.thread_layouts += 1;
                }
            }
            // Drawn again: laid out anew there if more changed meanwhile.
            view.update(cx, |_, cx| cx.notify()).ok();
        }));
    }
}

impl TreemapView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            tree: None,
            matches: None,
            root: 0,
            hovered: None,
            selected: None,
            layout: Rc::default(),
            focus: cx.focus_handle(),
        }
    }

    pub fn set_tree(&mut self, tree: SharedTree, cx: &mut Context<Self>) {
        self.root = tree.borrow().root();
        self.tree = Some(tree);
        self.hovered = None;
        self.selected = None;
        cx.notify();
    }

    /// Show `node`: a directory becomes the map's root, a file is shown
    /// highlighted inside its directory.
    pub fn show(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let tree = tree.borrow();
        let n = tree.node(node);
        if n.is_dir() {
            self.root = node;
            self.selected = None;
        } else {
            self.root = n.parent;
            self.selected = Some(node);
        }
        cx.notify();
    }

    /// While searching: draw only the matches (`None`: everything).
    pub fn set_matches(&mut self, matches: Option<Matches>, cx: &mut Context<Self>) {
        self.matches = matches;
        cx.notify();
    }

    /// Highlight an entry without changing what the map shows.
    pub fn highlight(&mut self, node: Option<NodeId>, cx: &mut Context<Self>) {
        self.selected = node;
        cx.notify();
    }

    fn zoom_out(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let parent = tree.borrow().node(self.root).parent;
        if parent != NO_NODE {
            self.selected = Some(self.root);
            self.root = parent;
            cx.emit(TreemapEvent::Zoom(parent));
            cx.notify();
        }
    }

    fn hit(&self, position: Point<Pixels>) -> Option<NodeId> {
        let layout = self.layout.borrow();
        treemap::hit_test(&layout.tiles, position.x.as_f32(), position.y.as_f32()).map(|t| t.node)
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let (Some(tree), Some(node)) = (self.tree.clone(), self.hit(event.position)) else {
            return;
        };
        let tree = tree.borrow();
        if event.click_count >= 2 {
            // Zoom into the directory under the pointer, or the file's directory.
            let target = if tree.node(node).is_dir() { node } else { tree.node(node).parent };
            if target != NO_NODE && target != self.root {
                self.root = target;
                self.selected = None;
                cx.emit(TreemapEvent::Zoom(target));
            }
        } else if node != self.root {
            self.selected = Some(node);
            cx.emit(TreemapEvent::Select(node));
        }
        cx.notify();
    }

    fn render_header(&self, tree: &TreeView, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let root = tree.node(self.root);
        let title = if self.root == tree.root() {
            crate::model::display_name(tree, self.root).to_string()
        } else {
            tree.path(self.root).display().to_string()
        };
        h_flex()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Button::new("zoom-out")
                    .small()
                    .ghost()
                    .label("↑")
                    .disabled(root.parent == NO_NODE)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_out(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_sm()
                    .child(title),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format::bytes(size_shown(tree, self.root, self.matches.as_ref()))),
            )
    }

    fn render_footer(&self, tree: &TreeView, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let text = match self.hovered.or(self.selected) {
            Some(node) => {
                let size = size_shown(tree, node, self.matches.as_ref());
                let total = size_shown(tree, self.root, self.matches.as_ref());
                let share = if total > 0 { size as f64 / total as f64 } else { 0.0 };
                tr!(
                    "{path} · {size} · {share} of the view",
                    path = tree.path(node).display(),
                    size = format::bytes(size),
                    share = format::percent(share),
                )
            }
            None => tr!("Double-click: zoom in · Right-click: zoom out").to_string(),
        };
        div()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.muted_foreground)
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(text)
    }
}

/// Colours resolved from the theme once per frame.
#[derive(Clone, Copy)]
struct Palette {
    dir_fill: [Hsla; 2],
    dir_border: Hsla,
    header_text: Hsla,
    file_text: Hsla,
    link_fill: Hsla,
    no_ext: Hsla,
    hover: Hsla,
    selected: Hsla,
    file_lightness: f32,
}

impl Palette {
    fn from_theme(cx: &App) -> Self {
        let theme = cx.theme();
        let dark = theme.is_dark();
        Self {
            dir_fill: [theme.muted, theme.background],
            dir_border: theme.border,
            header_text: theme.foreground,
            file_text: hsla(0., 0., 0.08, 0.85),
            link_fill: theme.muted_foreground.opacity(0.25),
            no_ext: hsla(0., 0., if dark { 0.55 } else { 0.72 }, 1.),
            hover: theme.foreground,
            selected: theme.primary,
            file_lightness: if dark { 0.58 } else { 0.68 },
        }
    }

    /// Same extension, same colour: a stable hue from the extension's hash.
    fn file_fill(&self, name: &str) -> Hsla {
        let Some((_, ext)) = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) else {
            return self.no_ext;
        };
        let mut hash: u32 = 2166136261;
        for b in ext.bytes() {
            hash = (hash ^ b.to_ascii_lowercase() as u32).wrapping_mul(16777619);
        }
        let hue = (hash % 360) as f32 / 360.0;
        hsla(hue, 0.5, self.file_lightness, 1.)
    }
}

fn to_bounds(r: &Rect) -> Bounds<Pixels> {
    Bounds::new(point(px(r.x), px(r.y)), size(px(r.w), px(r.h)))
}

fn paint_label(
    text: String,
    origin: Point<Pixels>,
    clip: Bounds<Pixels>,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text.into(), px(LABEL_SIZE), &[run], None);
    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
        line.paint(origin, px(LINE_HEIGHT), TextAlign::Left, None, window, cx)
            .ok();
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_tiles(
    tree: &TreeView,
    tiles: &[Tile],
    matches: Option<&Matches>,
    hovered: Option<NodeId>,
    selected: Option<NodeId>,
    palette: Palette,
    window: &mut Window,
    cx: &mut App,
) {
    for tile in tiles {
        let bounds = to_bounds(&tile.rect);
        match tile.kind {
            NodeKind::Dir => {
                let fill = palette.dir_fill[tile.depth as usize % 2];
                window.paint_quad(quad(
                    bounds,
                    px(0.),
                    fill,
                    px(1.),
                    palette.dir_border,
                    BorderStyle::Solid,
                ));
                if tile.has_header {
                    let label = format!(
                        "{}  {}",
                        tree.display_name(tile.node),
                        format::bytes(size_shown(tree, tile.node, matches))
                    );
                    let strip = to_bounds(&tile.rect.inset(4.0, 0.0, 4.0, 0.0));
                    let origin = point(strip.origin.x, strip.origin.y + px(1.));
                    paint_label(label, origin, strip, palette.header_text, window, cx);
                }
            }
            NodeKind::File | NodeKind::Link => {
                let name = tree.name(tile.node);
                let fill = if tile.kind == NodeKind::Link {
                    palette.link_fill
                } else {
                    palette.file_fill(name)
                };
                window.paint_quad(quad(
                    bounds,
                    px(0.),
                    fill,
                    px(1.),
                    fill.opacity(0.6).blend(hsla(0., 0., 0., 0.35)),
                    BorderStyle::Solid,
                ));
                if tile.rect.w >= 40.0 && tile.rect.h >= LINE_HEIGHT + 4.0 {
                    let inner = to_bounds(&tile.rect.inset(3.0, 2.0, 3.0, 2.0));
                    paint_label(name.to_string(), inner.origin, inner, palette.file_text, window, cx);
                }
            }
        }
    }

    // Highlights on top of everything.
    for (node, color) in [(selected, palette.selected), (hovered, palette.hover)] {
        let Some(node) = node else { continue };
        if let Some(tile) = tiles.iter().find(|t| t.node == node) {
            window.paint_quad(quad(
                to_bounds(&tile.rect),
                px(0.),
                transparent_black(),
                px(2.),
                color,
                BorderStyle::Solid,
            ));
        }
    }
}

impl Render for TreemapView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let Some(shared) = self.tree.clone() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child(tr!("The treemap of the selected folder appears here."))
                .into_any_element();
        };

        let layout = self.layout.clone();
        let root = self.root;
        let hovered = self.hovered;
        let selected = self.selected;
        let palette = Palette::from_theme(cx);
        let (prepaint_tree, paint_tree) = (shared.clone(), shared.clone());
        let (prepaint_matches, paint_matches) = (self.matches.clone(), self.matches.clone());
        let view = cx.entity().downgrade();

        let map = canvas(
            move |bounds, _, cx| {
                let rect = Rect::new(
                    bounds.origin.x.as_f32(),
                    bounds.origin.y.as_f32(),
                    bounds.size.width.as_f32(),
                    bounds.size.height.as_f32(),
                );
                LayoutCache::ensure(&layout, &prepaint_tree, root, rect, prepaint_matches.as_ref(), &view, cx);
                layout
            },
            move |_, layout, window, cx| {
                let layout = layout.borrow();
                let tree = paint_tree.borrow();
                paint_tiles(&tree, &layout.tiles, paint_matches.as_ref(), hovered, selected, palette, window, cx);
            },
        )
        .size_full();

        let tree = shared.borrow();
        v_flex()
            .size_full()
            .child(self.render_header(&tree, cx))
            .child(
                div()
                    .id("treemap")
                    .flex_1()
                    .min_h(px(0.))
                    .p_1()
                    .child(map)
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        let hit = this.hit(event.position);
                        if hit != this.hovered {
                            this.hovered = hit;
                            cx.notify();
                        }
                    }))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered && this.hovered.is_some() {
                            this.hovered = None;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.on_mouse_down(event, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| this.zoom_out(cx)),
                    ),
            )
            .child(self.render_footer(&tree, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::TreemapView;
    use crate::model::Matches;
    use gpui_kit::TestAppContext;
    use std::sync::Arc;
    use platzwart_core::search::{self, Exclusions, Query, SearchOptions};

    /// While searching the map draws only the matches (drawn in a window
    /// never shown), and everything again once the search ends.
    #[gpui_kit::test]
    fn draws_only_the_matches(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = std::env::temp_dir().join(format!("platzwart-map-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("filme")).unwrap();
        std::fs::write(root.join("src/main.rs"), vec![0u8; 3000]).unwrap();
        std::fs::write(root.join("src/logo.png"), vec![0u8; 5000]).unwrap();
        std::fs::write(root.join("filme/urlaub.mp4"), vec![0u8; 90000]).unwrap();
        let scanned = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let top = scanned.node(scanned.root()).first_child;
        let query = Query::new(&SearchOptions { extensions: vec!["rs".into()], ..Default::default() }).unwrap().unwrap();
        let hits = search::find_by_name(&scanned.view(platzwart_core::ALL), top, &query, &Exclusions::default(), usize::MAX);
        let matches = Matches { hits: Arc::new(hits.iter().copied().collect()), matched: Arc::new(search::matched_below(&scanned.view(platzwart_core::ALL), &hits)) };
        let shared = crate::model::SharedTree::new(scanned, platzwart_core::ALL);

        let (map, cx) = cx.add_window_view(|_, cx| TreemapView::new(cx));
        let drawn = |cx: &mut gpui_kit::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let tree = shared.borrow();
            let mut names: Vec<String> =
                map.read_with(cx, |m, _| m.layout.borrow().tiles.iter().skip(1).map(|t| tree.name(t.node).to_string()).collect());
            names.sort();
            names
        };
        map.update(cx, |m, cx| {
            m.set_tree(shared.clone(), cx);
            m.show(top, cx);
        });
        assert_eq!(drawn(cx), ["filme", "logo.png", "main.rs", "src", "urlaub.mp4"]);
        map.update(cx, |m, cx| m.set_matches(Some(matches), cx));
        assert_eq!(drawn(cx), ["main.rs", "src"]);
        map.update(cx, |m, cx| m.set_matches(None, cx));
        assert_eq!(drawn(cx).len(), 5);
        assert_eq!(map.read_with(cx, |m, _| m.layout.borrow().thread_layouts), 0, "few: at once");

        // Many below the folder (here: from one on): laid out on a thread,
        // the same tiles.
        map.update(cx, |m, cx| {
            let mut layout = m.layout.borrow_mut();
            (layout.thread_from, layout.key) = (1, None);
            drop(layout);
            cx.notify();
        });
        assert_eq!(drawn(cx), ["filme", "logo.png", "main.rs", "src", "urlaub.mp4"]);
        assert!(map.read_with(cx, |m, _| m.layout.borrow().thread_layouts) >= 1, "on a thread");
    }
}
