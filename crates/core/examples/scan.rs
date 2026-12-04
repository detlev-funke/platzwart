//! Scan from the command line: one folder, or all local drives without an
//! argument. Prints totals, the largest entries, and times the treemap layout.
//!
//!     cargo run --release -p platzwart-core --example scan -- C:\Users
//!     cargo run --release -p platzwart-core --example scan

use std::time::Duration;

use platzwart_core::treemap::{self, LayoutOptions, Rect};
use platzwart_core::{FsTree, NodeId, ScanRoot, browse, format, scan};

fn main() {
    let (roots, excluded) = match std::env::args().nth(1) {
        Some(path) => (vec![ScanRoot { label: path.clone(), path: path.into() }], Vec::new()),
        None => browse::scan_roots(),
    };
    for root in &roots {
        println!("Scanning {} ({})", root.label, root.path.display());
    }

    let (mut tree, mut scanner) = scan::start(roots, excluded);
    while !scanner.drain_into(&mut tree, Duration::from_millis(50)) {
        std::thread::sleep(Duration::from_millis(50));
    }

    let r = tree.node(tree.root());
    println!(
        "{} · {} files · {} folders · {} unreadable · {} · {} entries in the index",
        format::bytes(r.size),
        format::count(r.files),
        format::count(r.dirs),
        format::count(tree.errors),
        format::seconds(scanner.elapsed()),
        format::count(tree.len() as u64),
    );
    println!(
        "Index: {} on the heap, {:.1} bytes per entry",
        format::bytes(tree.heap_bytes() as u64),
        tree.heap_bytes() as f64 / tree.len().max(1) as f64
    );
    for top in tree.live_children(tree.root()) {
        println!("{}  {}", tree.display_name(top), format::bytes(tree.node(top).size));
        for id in largest(&tree, top, 8) {
            println!(
                "  {:>10}  {:>7}  {}",
                format::bytes(tree.node(id).size),
                format::percent(tree.share_of_parent(id)),
                tree.name(id)
            );
        }
    }

    let exclusions = platzwart_core::search::Exclusions {
        folders: vec!["node_modules".into(), ".git".into(), "target".into()],
        extensions: vec!["log".into(), "tmp".into()],
        ..Default::default()
    };
    // As a second window would have it: a lens of its own.
    let window = 1;
    let (before, started) = (tree.heap_bytes(), std::time::Instant::now());
    tree.set_exclusions(window, Some(&exclusions));
    let elapsed = started.elapsed();
    let view = tree.view(window);
    println!(
        "Without node_modules, .git, target, *.log, *.tmp: {} · {} files (recounted in {:.1} ms, the lens takes {})",
        format::bytes(view.node(view.root()).size),
        format::count(view.node(view.root()).files),
        elapsed.as_secs_f64() * 1000.0,
        format::bytes((view.heap_bytes() - before) as u64),
    );
    drop(view);
    tree.drop_lens(window);

    let started = std::time::Instant::now();
    let bounds = Rect::new(0.0, 0.0, 1200.0, 800.0);
    let tiles = treemap::layout(&tree.view(platzwart_core::ALL), tree.root(), bounds, &LayoutOptions::default());
    println!(
        "Treemap 1200×800: {} tiles in {:.1} ms",
        format::count(tiles.len() as u64),
        started.elapsed().as_secs_f64() * 1000.0
    );
}

fn largest(tree: &FsTree, id: NodeId, n: usize) -> Vec<NodeId> {
    let mut children: Vec<_> = tree.live_children(id).collect();
    children.sort_by_key(|&c| std::cmp::Reverse(tree.node(c).size));
    children.truncate(n);
    children
}
