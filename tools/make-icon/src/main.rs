//! Renders `assets/platzwart.svg` into `assets/platzwart.ico` (all Windows
//! icon sizes) and `assets/platzwart-{256,1024}.png`.

use std::fs::File;
use std::path::{Path, PathBuf};

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};

const ICO_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

fn main() {
    let assets: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let svg = std::fs::read_to_string(assets.join("platzwart.svg")).expect("read SVG");
    let tree = Tree::from_str(&svg, &Options::default()).expect("parse SVG");

    let mut icon = ico::IconDir::new(ico::ResourceType::Icon);
    for size in ICO_SIZES {
        let pixmap = render(&tree, size);
        let image = ico::IconImage::from_rgba_data(size, size, straight_rgba(&pixmap));
        icon.add_entry(ico::IconDirEntry::encode(&image).expect("encode icon"));
    }
    icon.write(File::create(assets.join("platzwart.ico")).expect("create .ico")).expect("write .ico");

    for size in [256, 1024] {
        render(&tree, size).save_png(assets.join(format!("platzwart-{size}.png"))).expect("write PNG");
    }
    println!("wrote {}", assets.canonicalize().unwrap_or(assets).display());
}

fn render(tree: &Tree, size: u32) -> Pixmap {
    let mut pixmap = Pixmap::new(size, size).expect("non-zero size");
    let scale = size as f32 / tree.size().width();
    resvg::render(tree, Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap
}

/// tiny-skia stores premultiplied alpha; .ico wants straight alpha.
fn straight_rgba(pixmap: &Pixmap) -> Vec<u8> {
    pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}
