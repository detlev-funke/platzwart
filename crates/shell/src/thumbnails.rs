//! Thumbnails as the freedesktop.org desktops keep them (the Thumbnail
//! Managing Standard): pictures the file managers – Files, Dolphin, Thunar,
//! Nemo … – made for every type they have a thumbnailer for (videos, PDFs,
//! photos, fonts …), in `~/.cache/thumbnails/{normal,large,x-large,xx-large}`
//! under the MD5 of the file's URI, valid while the file's time of change
//! is the one noted in them. An image the cache has nothing for is read
//! here, from the file itself; nothing is written to the cache.
//!
//! Compiled for its tests everywhere; only the Linux backend uses it.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};

use crate::Icon;
use crate::freedesktop::file_uri;

/// The cache's folders, by the size their pictures fit into.
const SIZES: [(u32, &str); 4] = [(128, "normal"), (256, "large"), (512, "x-large"), (1024, "xx-large")];

/// Images larger than this (as files) are not read for a picture.
const LARGEST_IMAGE: u64 = 256 << 20;

/// Where the desktop keeps the thumbnails: `$XDG_CACHE_HOME/thumbnails`,
/// else `~/.cache/thumbnails`.
pub(crate) fn cache_dir() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|dir| dir.has_root());
    let base = xdg.or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cache")))?;
    Some(base.join("thumbnails"))
}

/// A picture of the file at `path` that fits in a `size` square (not
/// enlarged): from the thumbnail cache `cache`, else from the file itself
/// if it is an image this build reads. `None` for folders and for files
/// with nothing to show.
pub(crate) fn thumbnail(cache: Option<&Path>, path: &Path, size: u32) -> Option<Icon> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    cache.and_then(|cache| cached(cache, path, mtime, size)).or_else(|| from_image(path, meta.len(), size))
}

fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

/// The URIs a file may be cached under: as GLib writes it (GNOME, Xfce,
/// Cinnamon, MATE), and as Qt does (KDE), which leaves `;` as it is.
fn uris(path: &[u8]) -> Vec<String> {
    let glib = file_uri(path);
    let qt = glib.replace("%3B", ";");
    if qt == glib { vec![glib] } else { vec![glib, qt] }
}

/// The cache's files for `uri`, best first: the smallest folder whose
/// pictures are at least `size`, then the larger ones, then the smaller.
fn candidates(cache: &Path, uri: &str, size: u32) -> Vec<PathBuf> {
    let name = format!("{:x}.png", md5::compute(uri.as_bytes()));
    let (large, small): (Vec<_>, Vec<_>) = SIZES.iter().partition(|(fits, _)| *fits >= size);
    large.iter().chain(small.iter().rev()).map(|(_, dir)| cache.join(dir).join(&name)).collect()
}

fn cached(cache: &Path, path: &Path, mtime: u64, size: u32) -> Option<Icon> {
    uris(&path_bytes(path)).iter().find_map(|uri| {
        candidates(cache, uri, size).iter().find_map(|file| valid_picture(&std::fs::read(file).ok()?, uri, mtime, size))
    })
}

/// The picture in `png` if it shows `uri` as it is now – changed at
/// `mtime` (seconds since 1970) –, fitted into `size`.
fn valid_picture(png: &[u8], uri: &str, mtime: u64, size: u32) -> Option<Icon> {
    let mut reader = png::Decoder::new(Cursor::new(png)).read_info().ok()?;
    // The notes may come after the picture's data.
    reader.finish().ok()?;
    let info = reader.info();
    let text = |key: &str| {
        let plain = info.uncompressed_latin1_text.iter().find(|chunk| chunk.keyword == key).map(|chunk| chunk.text.clone());
        plain.or_else(|| info.utf8_text.iter().find(|chunk| chunk.keyword == key).and_then(|chunk| chunk.get_text().ok()))
    };
    if text("Thumb::URI")? != uri {
        return None;
    }
    let noted = text("Thumb::MTime")?;
    let noted = noted.trim();
    // Seconds; a few thumbnailers write a fraction too.
    let noted = noted.parse::<u64>().ok().or_else(|| noted.parse::<f64>().ok().map(|secs| secs as u64))?;
    if noted != mtime {
        return None;
    }
    Some(fit(image::load_from_memory_with_format(png, ImageFormat::Png).ok()?, size))
}

/// An image file this build can read (by its ending, then by its content),
/// turned upright as its EXIF says and fitted into `size`.
fn from_image(path: &Path, len: u64, size: u32) -> Option<Icon> {
    let format = ImageFormat::from_extension(path.extension()?)?;
    if !format.reading_enabled() || len > LARGEST_IMAGE {
        return None;
    }
    let mut decoder = ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Some(fit(image, size))
}

/// `image` made smaller to fit in a `size` square, never larger.
pub(crate) fn fit(image: DynamicImage, size: u32) -> Icon {
    let image = if image.width() > size || image.height() > size { image.thumbnail(size, size) } else { image };
    let rgba = image.into_rgba8();
    Icon { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("platzwart-thumbs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A `width`×`height` PNG of one colour, with these text chunks.
    fn png_of(width: u32, height: u32, rgba: [u8; 4], texts: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            for (key, text) in texts {
                encoder.add_text_chunk(key.to_string(), text.to_string()).unwrap();
            }
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&rgba.repeat((width * height) as usize)).unwrap();
        }
        out
    }

    fn mtime(path: &Path) -> u64 {
        std::fs::metadata(path).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs()
    }

    /// The cache's file for `path` in folder `dir` (`normal`, `large` …).
    fn cache_file(cache: &Path, dir: &str, path: &Path) -> PathBuf {
        let uri = file_uri(&path_bytes(path));
        let file = cache.join(dir).join(format!("{:x}.png", md5::compute(uri.as_bytes())));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        file
    }

    /// Its file name is the MD5 of the URI, as the standard's own example
    /// has it.
    #[test]
    fn named_by_the_md5_of_the_uri() {
        let cache = Path::new("/c");
        let found = candidates(cache, "file:///home/jens/photos/me.png", 128);
        assert_eq!(found[0], cache.join("normal").join("c6ee772d9e49320e97ec29a7eb5b1697.png"));
        // Best first: what fits the size, larger ones, then smaller ones.
        let dirs = |size| candidates(cache, "x", size).iter().map(|f| f.parent().unwrap().file_name().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(dirs(200), ["large", "x-large", "xx-large", "normal"]);
        assert_eq!(dirs(2000), ["xx-large", "x-large", "large", "normal"]);
        assert_eq!(uris(b"/a;b c"), ["file:///a%3Bb%20c", "file:///a;b%20c"]);
        assert_eq!(uris(b"/a b"), ["file:///a%20b"]);
    }

    /// A picture in the cache counts while the file is as it was then.
    #[test]
    fn from_the_cache_while_it_holds() {
        let dir = temp("cache");
        let cache = dir.join("thumbnails");
        let video = dir.join("Urlaub 2024.mp4");
        std::fs::write(&video, b"not really a video").unwrap();
        let uri = file_uri(&path_bytes(&video));
        let when = mtime(&video).to_string();

        // Nothing cached, and no image: nothing.
        assert!(thumbnail(Some(&cache), &video, 128).is_none());

        // Cached for the file as it is: shown, made smaller to fit.
        let large = cache_file(&cache, "large", &video);
        std::fs::write(&large, png_of(256, 128, [10, 20, 30, 255], &[("Thumb::URI", &uri), ("Thumb::MTime", &when)])).unwrap();
        let icon = thumbnail(Some(&cache), &video, 128).expect("from the cache");
        assert_eq!((icon.width, icon.height), (128, 64));
        assert_eq!(&icon.rgba[..4], [10, 20, 30, 255]);
        // Asked larger: not enlarged.
        let icon = thumbnail(Some(&cache), &video, 1000).unwrap();
        assert_eq!((icon.width, icon.height), (256, 128));

        // Noted for another time of change, or for another file: stale.
        std::fs::write(&large, png_of(8, 8, [0; 4], &[("Thumb::URI", &uri), ("Thumb::MTime", "12345")])).unwrap();
        assert!(thumbnail(Some(&cache), &video, 128).is_none());
        std::fs::write(&large, png_of(8, 8, [0; 4], &[("Thumb::URI", "file:///other.mp4"), ("Thumb::MTime", &when)])).unwrap();
        assert!(thumbnail(Some(&cache), &video, 128).is_none());
        // Without the notes: not trusted.
        std::fs::write(&large, png_of(8, 8, [0; 4], &[])).unwrap();
        assert!(thumbnail(Some(&cache), &video, 128).is_none());

        // A stale one in "normal" is passed over for a good one in
        // "x-large"; a fraction of a second in the note is fine.
        std::fs::write(cache_file(&cache, "x-large", &video), png_of(4, 4, [1, 2, 3, 255], &[("Thumb::URI", &uri), ("Thumb::MTime", &format!("{when}.25"))])).unwrap();
        let icon = thumbnail(Some(&cache), &video, 128).expect("the good one");
        assert_eq!(&icon.rgba[..4], [1, 2, 3, 255]);

        // A folder has none.
        assert!(thumbnail(Some(&cache), &dir, 128).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An image the cache has nothing for is read from the file.
    #[test]
    fn images_from_the_file() {
        let dir = temp("images");
        let photo = dir.join("Foto.PNG");
        std::fs::write(&photo, png_of(400, 100, [200, 100, 50, 255], &[])).unwrap();
        let icon = thumbnail(Some(&dir.join("no-cache")), &photo, 200).expect("read from the file");
        assert_eq!((icon.width, icon.height), (200, 50));
        assert_eq!(&icon.rgba[..4], [200, 100, 50, 255]);
        // Small ones stay small; no cache at all is fine.
        let icon = thumbnail(None, &photo, 1024).unwrap();
        assert_eq!((icon.width, icon.height), (400, 100));

        // Not an image by its ending, or not one inside: nothing.
        let text = dir.join("liesmich.txt");
        std::fs::write(&text, b"hello").unwrap();
        assert!(thumbnail(None, &text, 128).is_none());
        let broken = dir.join("kaputt.jpg");
        std::fs::write(&broken, b"no JPEG at all").unwrap();
        assert!(thumbnail(None, &broken, 128).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
