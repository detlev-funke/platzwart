//! Squarified treemap layout (Bruls, Huizing, van Wijk 2000).
//!
//! [`squarify`] splits one rectangle among weighted items so the pieces stay
//! as close to square as possible. [`layout`] applies it recursively to an
//! [`FsTree`](crate::FsTree), giving directories a frame with a header
//! strip, and stops where tiles would become too small to see. The tile
//! count therefore depends on the pixel area, not on how many files the
//! tree holds.

use std::collections::{HashMap, HashSet};

use crate::search::Matched;
use crate::tree::{NodeId, NodeKind, TreeView};

/// A rectangle: top-left corner, width and height, in pixels.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    #[allow(missing_docs)]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[allow(missing_docs)]
    pub fn area(&self) -> f32 {
        self.w * self.h
    }

    /// Whether the point lies inside; the right and bottom edges are outside.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    /// Shrink by `left/top/right/bottom`; never below zero size.
    pub fn inset(&self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            x: self.x + left,
            y: self.y + top,
            w: (self.w - left - right).max(0.0),
            h: (self.h - top - bottom).max(0.0),
        }
    }
}

/// Split `rect` among `weights`, which must be sorted largest first.
///
/// Returns one rectangle per weight, in the same order. Zero weights get an
/// empty rectangle.
pub fn squarify(weights: &[u64], rect: Rect) -> Vec<Rect> {
    let mut out = vec![Rect::default(); weights.len()];
    let total: f64 = weights.iter().map(|&w| w as f64).sum();
    if total <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
        return out;
    }

    let scale = rect.w as f64 * rect.h as f64 / total;
    let areas: Vec<f64> = weights.iter().map(|&w| w as f64 * scale).collect();
    let n = areas.iter().position(|&a| a <= 0.0).unwrap_or(areas.len());

    let (mut x, mut y, mut w, mut h) = (rect.x as f64, rect.y as f64, rect.w as f64, rect.h as f64);
    let mut start = 0;
    while start < n {
        let side = w.min(h);
        // Grow the row while that does not worsen its worst aspect ratio.
        let mut end = start + 1;
        let mut sum = areas[start];
        let mut worst = worst_ratio(areas[start], areas[start], sum, side);
        while end < n {
            let next_sum = sum + areas[end];
            let next_worst = worst_ratio(areas[start], areas[end], next_sum, side);
            if next_worst > worst {
                break;
            }
            sum = next_sum;
            worst = next_worst;
            end += 1;
        }

        let last_row = end == n;
        if w >= h {
            // Column along the left edge.
            let thickness = if last_row { w } else { sum / h };
            let mut cy = y;
            for i in start..end {
                let ih = if i + 1 == end { y + h - cy } else { areas[i] / thickness };
                out[i] = Rect::new(x as f32, cy as f32, thickness as f32, ih as f32);
                cy += ih;
            }
            x += thickness;
            w -= thickness;
        } else {
            // Row along the top edge.
            let thickness = if last_row { h } else { sum / w };
            let mut cx = x;
            for i in start..end {
                let iw = if i + 1 == end { x + w - cx } else { areas[i] / thickness };
                out[i] = Rect::new(cx as f32, y as f32, iw as f32, thickness as f32);
                cx += iw;
            }
            y += thickness;
            h -= thickness;
        }
        start = end;
    }
    out
}

/// Worst aspect ratio of a row with largest item `max`, smallest `min` and
/// total area `sum`, laid along a side of length `side`.
fn worst_ratio(max: f64, min: f64, sum: f64, side: f64) -> f64 {
    let side2 = side * side;
    let sum2 = sum * sum;
    (side2 * max / sum2).max(sum2 / (side2 * min))
}

/// How [`layout`] draws: sizes in pixels, and where it stops.
#[derive(Clone, Copy, Debug)]
pub struct LayoutOptions {
    /// Tiles narrower or lower than this are not emitted.
    pub min_side: f32,
    /// Gap between a directory frame and its children.
    pub padding: f32,
    /// Height of a directory's title strip, when the directory is big enough.
    pub header: f32,
    /// A directory gets a title strip when it is at least this wide and tall.
    pub header_min: (f32, f32),
    /// Hard cap on emitted tiles.
    pub max_tiles: usize,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            min_side: 3.0,
            padding: 2.0,
            header: 16.0,
            header_min: (60.0, 40.0),
            max_tiles: 150_000,
        }
    }
}

/// One rectangle of the map: an entry and where it is drawn.
#[derive(Clone, Copy, Debug)]
pub struct Tile {
    /// The entry it shows.
    pub node: NodeId,
    /// Where it is drawn, in pixels.
    pub rect: Rect,
    /// Levels below the laid-out root, which has 0.
    pub depth: u16,
    /// File, folder or link.
    pub kind: NodeKind,
    /// The directory was drawn with a title strip.
    pub has_header: bool,
}

/// The matches of a search, for a map of only them: the hits (a matching
/// folder whole, with everything inside it) and what of them lies below
/// each folder (see [`crate::search::matched_below`]).
#[derive(Clone, Copy, Debug)]
pub struct Only<'a> {
    /// The entries that match; a matching folder counts with everything inside it.
    pub hits: &'a HashSet<NodeId>,
    /// What of the matches lies below each folder.
    pub matched: &'a HashMap<NodeId, Matched>,
}

impl Only<'_> {
    /// The size of `id` among the matches.
    pub fn size(&self, tree: &TreeView, id: NodeId) -> u64 {
        let whole = tree.ancestors_and_self(id).any(|a| self.hits.contains(&a));
        self.size_within(tree, id, whole)
    }

    /// The same, knowing whether `id` lies in a match (or is one) as a whole.
    fn size_within(&self, tree: &TreeView, id: NodeId, whole: bool) -> u64 {
        let node = tree.node(id);
        if whole || self.hits.contains(&id) {
            node.size
        } else if node.is_dir() {
            self.matched.get(&id).map_or(0, |m| m.bytes)
        } else {
            0
        }
    }
}

/// Lay out `root` and its descendants inside `bounds`.
///
/// Tiles come parents first, so later tiles paint over earlier ones and a hit
/// test can search from the back for the deepest tile under the pointer.
pub fn layout(tree: &TreeView, root: NodeId, bounds: Rect, opts: &LayoutOptions) -> Vec<Tile> {
    layout_only(tree, root, bounds, opts, None)
}

/// [`layout`], with `only` just the matches of a search, by their sizes.
pub fn layout_only(tree: &TreeView, root: NodeId, bounds: Rect, opts: &LayoutOptions, only: Option<Only>) -> Vec<Tile> {
    let mut tiles = Vec::new();
    if bounds.w < opts.min_side || bounds.h < opts.min_side {
        return tiles;
    }
    // Whether a node counts whole: always without a search, else in a match.
    let whole_at_root = only.is_none_or(|o| tree.ancestors_and_self(root).any(|a| o.hits.contains(&a)));
    let size = |id: NodeId, whole: bool| match only {
        Some(o) => o.size_within(tree, id, whole),
        None => tree.node(id).size,
    };

    let mut pending = vec![(root, bounds, 0u16, whole_at_root)];
    let mut children: Vec<(NodeId, u64)> = Vec::new();
    let mut weights = Vec::new();
    while let Some((id, rect, depth, whole)) = pending.pop() {
        if tiles.len() >= opts.max_tiles {
            break;
        }
        let node = tree.node(id);
        let has_header =
            node.is_dir() && rect.w >= opts.header_min.0 && rect.h >= opts.header_min.1;
        tiles.push(Tile { node: id, rect, depth, kind: node.kind, has_header });

        if !node.is_dir() || node.child_count == 0 || size(id, whole) == 0 {
            continue;
        }
        let top = if has_header { opts.header } else { opts.padding };
        let inner = rect.inset(opts.padding, top, opts.padding, opts.padding);
        if inner.w < opts.min_side || inner.h < opts.min_side {
            continue;
        }

        // squarify wants the largest first.
        children.clear();
        children.extend(tree.live_children(id).map(|c| (c, size(c, whole))).filter(|&(_, s)| s > 0));
        children.sort_unstable_by_key(|&(_, s)| std::cmp::Reverse(s));
        weights.clear();
        weights.extend(children.iter().map(|&(_, s)| s));
        let rects = squarify(&weights, inner);
        // Push in reverse so the largest child is laid out (and listed) first.
        for (&(child, _), child_rect) in children.iter().zip(rects).rev() {
            if child_rect.w >= opts.min_side && child_rect.h >= opts.min_side {
                let whole = whole || only.is_some_and(|o| o.hits.contains(&child));
                pending.push((child, child_rect, depth + 1, whole));
            }
        }
    }
    tiles
}

/// The deepest tile containing the point, if any.
pub fn hit_test(tiles: &[Tile], x: f32, y: f32) -> Option<&Tile> {
    tiles.iter().rev().find(|t| t.rect.contains(x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn squarify_fills_rect_proportionally() {
        let rect = Rect::new(10.0, 20.0, 600.0, 400.0);
        let weights = [6, 6, 4, 3, 2, 2, 1];
        let rects = squarify(&weights, rect);
        let total: u64 = weights.iter().sum();

        let area_sum: f32 = rects.iter().map(Rect::area).sum();
        assert!(approx(area_sum, rect.area()));
        for (r, &w) in rects.iter().zip(&weights) {
            let expected = rect.area() * w as f32 / total as f32;
            assert!((r.area() - expected).abs() / expected < 1e-3, "{r:?} vs {expected}");
            // Inside the bounds.
            assert!(r.x >= rect.x - 1e-3 && r.y >= rect.y - 1e-3);
            assert!(r.x + r.w <= rect.x + rect.w + 1e-3);
            assert!(r.y + r.h <= rect.y + rect.h + 1e-3);
        }
        // Squarified: no sliver worse than 1:4 for this classic example.
        for r in &rects {
            assert!(r.w.max(r.h) / r.w.min(r.h) < 4.0, "{r:?}");
        }
        // No overlaps.
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let overlap_w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
                let overlap_h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
                assert!(overlap_w <= 1e-3 || overlap_h <= 1e-3, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn squarify_handles_zero_and_empty() {
        assert!(squarify(&[], Rect::new(0.0, 0.0, 10.0, 10.0)).is_empty());
        let rects = squarify(&[5, 0], Rect::new(0.0, 0.0, 10.0, 10.0));
        assert!(approx(rects[0].area(), 100.0));
        assert_eq!(rects[1], Rect::default());
        let rects = squarify(&[0, 0], Rect::new(0.0, 0.0, 10.0, 10.0));
        assert!(rects.iter().all(|r| r.area() == 0.0));
    }

    #[test]
    fn layout_and_hit_test_on_scanned_tree() {
        use crate::scan::scan;
        use std::fs;

        let root = std::env::temp_dir().join(format!("platzwart-treemap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/big.bin"), vec![0u8; 3000]).unwrap();
        fs::write(root.join("a/b/mid.bin"), vec![0u8; 2000]).unwrap();
        fs::write(root.join("small.bin"), vec![0u8; 1000]).unwrap();
        let tree = scan(&root).unwrap();
        fs::remove_dir_all(&root).unwrap();
        let top = tree.node(tree.root()).first_child;

        let bounds = Rect::new(0.0, 0.0, 800.0, 600.0);
        let tiles = layout(&tree.view(crate::tree::ALL), top, bounds, &LayoutOptions::default());
        // folder, a, small.bin, big.bin, b, mid.bin
        assert_eq!(tiles.len(), 6);
        assert_eq!(tiles[0].node, top);
        assert!(tiles[0].has_header);
        // Parents come before their children.
        for (i, t) in tiles.iter().enumerate() {
            let parent = tree.node(t.node).parent;
            if t.node != top {
                assert!(tiles[..i].iter().any(|p| p.node == parent));
            }
        }

        // The centre of each file tile hits that file.
        for t in tiles.iter().filter(|t| t.kind == NodeKind::File) {
            let hit = hit_test(&tiles, t.rect.x + t.rect.w / 2.0, t.rect.y + t.rect.h / 2.0);
            assert_eq!(hit.map(|h| h.node), Some(t.node));
        }
        // The header strip of the folder hits the folder.
        assert_eq!(hit_test(&tiles, 400.0, 5.0).map(|h| h.node), Some(top));
        assert!(hit_test(&tiles, 900.0, 5.0).is_none());
    }

    /// While searching only the matches get tiles, by their sizes; a
    /// matching folder shows whole.
    #[test]
    fn only_the_matches() {
        use crate::scan::scan;
        use crate::search::{Exclusions, Query, SearchOptions, find_by_name, matched_below};
        use std::fs;

        let root = std::env::temp_dir().join(format!("platzwart-treemap-only-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/net")).unwrap();
        fs::create_dir_all(root.join("filme")).unwrap();
        fs::write(root.join("src/main.rs"), vec![0u8; 3000]).unwrap();
        fs::write(root.join("src/net/http.rs"), vec![0u8; 1000]).unwrap();
        fs::write(root.join("src/logo.png"), vec![0u8; 5000]).unwrap();
        fs::write(root.join("filme/urlaub.mp4"), vec![0u8; 90000]).unwrap();
        let tree = scan(&root).unwrap();
        fs::remove_dir_all(&root).unwrap();
        let top = tree.node(tree.root()).first_child;
        let names = |tiles: &[Tile]| {
            let mut names: Vec<String> = tiles.iter().skip(1).map(|t| tree.name(t.node).to_string()).collect();
            names.sort();
            names
        };
        let bounds = Rect::new(0.0, 0.0, 800.0, 600.0);
        let find = |options: SearchOptions| {
            let query = Query::new(&options).unwrap().unwrap();
            let hits = find_by_name(&tree.view(crate::tree::ALL), top, &query, &Exclusions::default(), usize::MAX);
            let matched = matched_below(&tree.view(crate::tree::ALL), &hits);
            (hits.into_iter().collect::<HashSet<_>>(), matched)
        };

        // `*.rs`: the two files and their folders, nothing else.
        let (hits, matched) = find(SearchOptions { extensions: vec!["rs".into()], ..Default::default() });
        let only = Only { hits: &hits, matched: &matched };
        let tiles = layout_only(&tree.view(crate::tree::ALL), top, bounds, &LayoutOptions::default(), Some(only));
        assert_eq!(names(&tiles), ["http.rs", "main.rs", "net", "src"]);
        assert_eq!(only.size(&tree.view(crate::tree::ALL), top), 4000);
        assert_eq!(only.size(&tree.view(crate::tree::ALL), tree.find_path(&root.join("filme")).unwrap()), 0);
        // main.rs takes three quarters of the matches.
        let main = tiles.iter().find(|t| tree.name(t.node) == "main.rs").unwrap();
        let src = tiles.iter().find(|t| tree.name(t.node) == "src").unwrap();
        assert!(main.rect.area() > src.rect.area() * 0.5, "{main:?} in {src:?}");

        // A matching folder ("src") shows whole, the png too.
        let (hits, matched) = find(SearchOptions { terms: vec!["src".into()], ..Default::default() });
        let tiles = layout_only(&tree.view(crate::tree::ALL), top, bounds, &LayoutOptions::default(), Some(Only { hits: &hits, matched: &matched }));
        assert_eq!(names(&tiles), ["http.rs", "logo.png", "main.rs", "net", "src"]);
    }
}
