//! Treemap of the scanned tree: directories as framed boxes with a title
//! strip, files as tiles coloured by extension.
//!
//! - Hover shows path and size below the map.
//! - Click selects (and reveals the entry in the table).
//! - Double-click on a directory zooms into it; right-click or ↑ zooms out.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use platzwart_core::tree::NO_NODE;
use platzwart_core::treemap::{self, LayoutOptions, Rect, Tile};
use platzwart_core::{FsTree, NodeId, NodeKind, format};

const LABEL_SIZE: f32 = 12.0;
const LINE_HEIGHT: f32 = 15.0;

pub enum TreemapEvent {
    /// The user clicked an entry.
    Select(NodeId),
    /// The map now shows this directory.
    Zoom(NodeId),
}

impl EventEmitter<TreemapEvent> for TreemapView {}

pub struct TreemapView {
    tree: Option<Arc<FsTree>>,
    root: NodeId,
    hovered: Option<NodeId>,
    selected: Option<NodeId>,
    layout: Rc<RefCell<LayoutCache>>,
}

/// Tiles in window coordinates, recomputed only when tree, root or bounds change.
#[derive(Default)]
struct LayoutCache {
    key: Option<(usize, NodeId, [i32; 4])>,
    tiles: Vec<Tile>,
}

impl LayoutCache {
    fn ensure(&mut self, tree: &Arc<FsTree>, root: NodeId, bounds: Rect) {
        let key = (
            Arc::as_ptr(tree) as usize,
            root,
            [bounds.x, bounds.y, bounds.w, bounds.h].map(|v| v.round() as i32),
        );
        if self.key != Some(key) {
            self.tiles = treemap::layout(tree, root, bounds, &LayoutOptions::default());
            self.key = Some(key);
        }
    }
}

impl TreemapView {
    pub fn new() -> Self {
        Self {
            tree: None,
            root: 0,
            hovered: None,
            selected: None,
            layout: Rc::default(),
        }
    }

    pub fn set_tree(&mut self, tree: Arc<FsTree>, cx: &mut Context<Self>) {
        self.root = tree.root();
        self.tree = Some(tree);
        self.hovered = None;
        self.selected = None;
        cx.notify();
    }

    /// Show `node`: a directory becomes the map's root, a file is shown
    /// highlighted inside its directory.
    pub fn show(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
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

    fn zoom_out(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let parent = tree.node(self.root).parent;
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
        let (Some(tree), Some(node)) = (&self.tree, self.hit(event.position)) else {
            return;
        };
        if event.click_count >= 2 {
            // Zoom into the directory under the pointer, or the file's directory.
            let target = if tree.node(node).is_dir() { node } else { tree.node(node).parent };
            if target != NO_NODE && target != self.root {
                self.root = target;
                self.selected = None;
                cx.emit(TreemapEvent::Zoom(target));
            }
        } else {
            self.selected = Some(node);
            cx.emit(TreemapEvent::Select(node));
        }
        cx.notify();
    }

    fn render_header(&self, tree: &FsTree, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let root = tree.node(self.root);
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
                    .child(tree.path(self.root).display().to_string()),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format::bytes(root.size)),
            )
    }

    fn render_footer(&self, tree: &FsTree, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let text = match self.hovered.or(self.selected) {
            Some(node) => {
                let n = tree.node(node);
                let share = if tree.node(self.root).size > 0 {
                    n.size as f64 / tree.node(self.root).size as f64
                } else {
                    0.0
                };
                format!(
                    "{} · {} · {} der Ansicht",
                    tree.path(node).display(),
                    format::bytes(n.size),
                    format::percent(share)
                )
            }
            None => "Doppelklick: hineinzoomen · Rechtsklick: herauszoomen".to_string(),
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

fn paint_tiles(
    tree: &FsTree,
    tiles: &[Tile],
    hovered: Option<NodeId>,
    selected: Option<NodeId>,
    palette: Palette,
    window: &mut Window,
    cx: &mut App,
) {
    for tile in tiles {
        let bounds = to_bounds(&tile.rect);
        let name = tree.name(tile.node);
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
                    let label = format!("{name}  {}", format::bytes(tree.node(tile.node).size));
                    let strip = to_bounds(&tile.rect.inset(4.0, 0.0, 4.0, 0.0));
                    let origin = point(strip.origin.x, strip.origin.y + px(1.));
                    paint_label(label, origin, strip, palette.header_text, window, cx);
                }
            }
            NodeKind::File | NodeKind::Link => {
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
    for (node, color, width) in [(selected, palette.selected, 2.), (hovered, palette.hover, 2.)] {
        let Some(node) = node else { continue };
        if let Some(tile) = tiles.iter().find(|t| t.node == node) {
            window.paint_quad(quad(
                to_bounds(&tile.rect),
                px(0.),
                transparent_black(),
                px(width),
                color,
                BorderStyle::Solid,
            ));
        }
    }
}

impl Render for TreemapView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let Some(tree) = self.tree.clone() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child("Nach dem Scan erscheint hier die Treemap.")
                .into_any_element();
        };

        let layout = self.layout.clone();
        let root = self.root;
        let hovered = self.hovered;
        let selected = self.selected;
        let palette = Palette::from_theme(cx);
        let paint_tree = tree.clone();

        let map = canvas(
            move |bounds, _, _| {
                let rect = Rect::new(
                    bounds.origin.x.as_f32(),
                    bounds.origin.y.as_f32(),
                    bounds.size.width.as_f32(),
                    bounds.size.height.as_f32(),
                );
                layout.borrow_mut().ensure(&tree, root, rect);
                layout
            },
            move |_, layout, window, cx| {
                let layout = layout.borrow();
                paint_tiles(&paint_tree, &layout.tiles, hovered, selected, palette, window, cx);
            },
        )
        .size_full();

        let tree = self.tree.clone().expect("checked above");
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
