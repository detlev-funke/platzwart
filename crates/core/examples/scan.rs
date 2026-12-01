//! Scan a folder from the command line and print totals and the largest children.
//!
//!     cargo run --release -p platzwart-core --example scan -- C:\Users

use platzwart_core::treemap::{self, LayoutOptions, Rect};
use platzwart_core::{Progress, format, scan};

fn main() {
    let root = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let tree = match scan(root.as_ref(), &Progress::default()) {
        Ok(tree) => tree,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    };
    let r = tree.node(tree.root());
    println!(
        "{}: {} · {} Dateien · {} Ordner · {} nicht lesbar · {} · {} Einträge im Index",
        tree.name(tree.root()),
        format::bytes(r.size),
        format::count(r.files),
        format::count(r.dirs),
        format::count(tree.errors),
        format::seconds(tree.elapsed),
        format::count(tree.len() as u64),
    );
    for id in r.children().take(10) {
        println!(
            "  {:>10}  {:>7}  {}",
            format::bytes(tree.node(id).size),
            format::percent(tree.share_of_parent(id)),
            tree.name(id)
        );
    }

    let started = std::time::Instant::now();
    let bounds = Rect::new(0.0, 0.0, 1200.0, 800.0);
    let tiles = treemap::layout(&tree, tree.root(), bounds, &LayoutOptions::default());
    println!(
        "Treemap 1200×800: {} Kacheln in {:.1} ms",
        format::count(tiles.len() as u64),
        started.elapsed().as_secs_f64() * 1000.0
    );
}
