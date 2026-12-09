//! Thumbnails as the freedesktop.org desktops keep them (the Thumbnail
//! Managing Standard): pictures the file managers – Files, Dolphin, Thunar,
//! Nemo … – made for every type they have a thumbnailer for (videos, PDFs,
//! photos, fonts …), in `~/.cache/thumbnails/{normal,large,x-large,xx-large}`
//! under the MD5 of the file's URI, valid while the file's time of change
//! is the one noted in them. An image the cache has nothing for is read
//! here, from the file itself. What else has none yet is made by the
//! desktop's thumbnailers (see `linux/thumbnailer.rs`): this module reads
//! their descriptions, builds their command lines and puts what they make
//! into the cache, as the standard has it, for every program.
//!
//! Compiled for its tests everywhere; only the Linux backend uses it.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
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

/// The cache's file with a picture of the file at `path` as it is now,
/// from a folder for at least `size` – else, unless `only_large`, the
/// largest of the smaller ones. For a preview, drawn from the file.
pub(crate) fn cached_file(cache: &Path, path: &Path, size: u32, only_large: bool) -> Option<PathBuf> {
    let meta = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let large = SIZES.iter().filter(|(fits, _)| *fits >= size).count();
    uris(&path_bytes(path)).iter().find_map(|uri| {
        let files = candidates(cache, uri, size);
        let files = if only_large { &files[..large] } else { &files[..] };
        files.iter().find(|file| std::fs::read(file).is_ok_and(|png| shows(&png, uri, mtime))).cloned()
    })
}

/// The picture in `png` if it shows `uri` as it is now – changed at
/// `mtime` (seconds since 1970) –, fitted into `size`.
fn valid_picture(png: &[u8], uri: &str, mtime: u64, size: u32) -> Option<Icon> {
    shows(png, uri, mtime).then_some(())?;
    Some(fit(image::load_from_memory_with_format(png, ImageFormat::Png).ok()?, size))
}

/// Whether the notes in `png` say it shows `uri` as it is now.
fn shows(png: &[u8], uri: &str, mtime: u64) -> bool {
    let Ok(mut reader) = png::Decoder::new(Cursor::new(png)).read_info() else { return false };
    // The notes may come after the picture's data.
    if reader.finish().is_err() {
        return false;
    }
    let info = reader.info();
    let text = |key: &str| {
        let plain = info.uncompressed_latin1_text.iter().find(|chunk| chunk.keyword == key).map(|chunk| chunk.text.clone());
        plain.or_else(|| info.utf8_text.iter().find(|chunk| chunk.keyword == key).and_then(|chunk| chunk.get_text().ok()))
    };
    let Some(noted) = text("Thumb::MTime").filter(|_| text("Thumb::URI").as_deref() == Some(uri)) else { return false };
    let noted = noted.trim();
    // Seconds; a few thumbnailers write a fraction too.
    noted.parse::<u64>().ok().or_else(|| noted.parse::<f64>().ok().map(|secs| secs as u64)) == Some(mtime)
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

/// The cache's folder for pictures asked at `size`, with the size its
/// pictures fit into: the smallest that is large enough.
pub(crate) fn flavor(size: u32) -> (u32, &'static str) {
    SIZES.into_iter().find(|(fits, _)| *fits >= size).unwrap_or(SIZES[SIZES.len() - 1])
}

/// Of the folders a thumbnailer `offers` to fill, the one for `size`: the
/// smallest large enough, else the largest.
pub(crate) fn offered_flavor(offers: &[String], size: u32) -> Option<&'static str> {
    let offered: Vec<(u32, &str)> = SIZES.into_iter().filter(|(_, name)| offers.iter().any(|offer| offer == name)).collect();
    offered.iter().find(|(fits, _)| *fits >= size).or(offered.last()).map(|(_, name)| *name)
}

/// A file's URI, as the cache names it (GLib's way).
pub(crate) fn uri_of(path: &Path) -> String {
    file_uri(&path_bytes(path))
}

/// Puts `image`, made of the file at `uri` as it was changed at `mtime`,
/// into the cache as the standard has it: fitted into the folder for
/// `size`, with those two noted in it, written whole (another name first,
/// then renamed) and readable only by the user.
pub(crate) fn store(cache: &Path, uri: &str, mtime: u64, image: &DynamicImage, size: u32) -> io::Result<PathBuf> {
    let (fits, dir) = flavor(size);
    let picture = fit(image.clone(), fits);
    let dir = cache.join(dir);
    private_dir(&dir)?;
    let name = format!("{:x}.png", md5::compute(uri.as_bytes()));
    let (file, temp) = (dir.join(&name), dir.join(format!(".{name}.{}.part", std::process::id())));
    let written = (|| {
        let out = io::BufWriter::new(private_file(&temp)?);
        let mut encoder = png::Encoder::new(out, picture.width, picture.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        for (key, text) in [("Thumb::URI", uri.to_owned()), ("Thumb::MTime", mtime.to_string()), ("Software", "Platzwart".to_owned())] {
            encoder.add_text_chunk(key.to_owned(), text).map_err(io::Error::other)?;
        }
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer.write_image_data(&picture.rgba).map_err(io::Error::other)?;
        writer.finish().map_err(io::Error::other)
    })()
    .and_then(|()| std::fs::rename(&temp, &file));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written.map(|()| file)
}

fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

fn private_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// A thumbnailer the desktop has installed (`thumbnailers/*.thumbnailer`
/// in the data folders, as GNOME runs them): a program that makes a
/// picture of the types it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Thumbnailer {
    /// The program that must be there for it to count.
    pub try_exec: Option<String>,
    /// Its command line, with `%i`, `%u`, `%o`, `%s` (see [`command_line`]).
    pub exec: String,
    pub mime_types: Vec<String>,
}

/// The `[Thumbnailer Entry]` of a `.thumbnailer` file; `None` without a
/// command or types.
pub(crate) fn parse_thumbnailer(text: &str) -> Option<Thumbnailer> {
    let (mut entry, mut try_exec, mut exec, mut mime_types) = (false, None, None, Vec::new());
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            entry = line == "[Thumbnailer Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| entry && !line.starts_with('#')) else { continue };
        let value = value.trim();
        match key.trim() {
            "TryExec" if !value.is_empty() => try_exec = Some(value.to_owned()),
            "Exec" if !value.is_empty() => exec = Some(value.to_owned()),
            "MimeType" => mime_types = value.split(';').map(str::trim).filter(|mime| !mime.is_empty()).map(str::to_owned).collect(),
            _ => {}
        }
    }
    Some(Thumbnailer { try_exec, exec: exec?, mime_types }).filter(|thumbnailer| !thumbnailer.mime_types.is_empty())
}

/// The program and its arguments for the command line `exec`, words
/// apart by spaces or "quoted" (`\` before `"`, `` ` ``, `$` and `\` in
/// quotes, as the Desktop Entry spec has it); in them `%i` is the file's
/// path, `%u` its URI, `%o` the picture to write, `%s` its size, `%%` a %.
/// `None` for a quote left open or no program.
pub(crate) fn command_line(exec: &str, input: &Path, uri: &str, output: &Path, size: u32) -> Option<Vec<OsString>> {
    let mut words = Vec::new();
    let (mut word, mut quoted, mut any) = (String::new(), false, false);
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            ' ' | '\t' if !quoted => {
                if any {
                    words.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => {
                word.push(if c == '\\' && quoted { chars.next()? } else { c });
                any = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if any {
        words.push(word);
    }
    let expand = |word: &str| {
        let mut out = OsString::new();
        let mut chars = word.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c.encode_utf8(&mut [0; 4]));
                continue;
            }
            match chars.next() {
                Some('i') => out.push(input),
                Some('u') => out.push(uri),
                Some('o') => out.push(output),
                Some('s') => out.push(size.to_string()),
                Some('%') => out.push("%"),
                // Codes for other things are left out.
                _ => {}
            }
        }
        out
    };
    let line: Vec<OsString> = words.iter().map(|word| expand(word)).collect();
    line.first().is_some_and(|program| !program.is_empty()).then_some(line)
}

/// The files the thumbnailer service was asked for, by the number it
/// gave each request, with who waits for them.
#[derive(Default)]
pub(crate) struct Waiting {
    by_request: HashMap<u32, Vec<(String, Sender<bool>)>>,
}

impl Waiting {
    pub fn asked(&mut self, request: u32, uri: String, done: Sender<bool>) {
        self.by_request.entry(request).or_default().push((uri, done));
    }

    /// Request `request` made (or not: `made`) the pictures of `uris`.
    pub fn answered(&mut self, request: u32, uris: &[String], made: bool) {
        let Some(waiting) = self.by_request.get_mut(&request) else { return };
        waiting.retain(|(uri, done)| {
            let answered = uris.contains(uri);
            if answered {
                let _ = done.send(made);
            }
            !answered
        });
    }

    /// Request `request` is done: what it said nothing about was not made.
    pub fn finished(&mut self, request: u32) {
        for (_, done) in self.by_request.remove(&request).unwrap_or_default() {
            let _ = done.send(false);
        }
    }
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

    /// What a thumbnailer made goes into the cache as the standard has it
    /// – and is then found there, by us as by every file manager.
    #[test]
    fn made_pictures_kept_for_everyone() {
        let dir = temp("store");
        let cache = dir.join("thumbnails");
        let video = dir.join("Film #1.mkv");
        std::fs::write(&video, b"not really a video").unwrap();
        let (uri, when) = (uri_of(&video), mtime(&video));
        assert_eq!(uri, file_uri(&path_bytes(&video)));
        let image = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(400, 200, image::Rgba([9, 8, 7, 255])));

        let file = store(&cache, &uri, when, &image, 100).unwrap();
        assert_eq!(file, cache_file(&cache, "normal", &video));
        let icon = thumbnail(Some(&cache), &video, 100).expect("found in the cache");
        assert_eq!((icon.width, icon.height), (100, 50));
        assert_eq!(&icon.rgba[..4], [9, 8, 7, 255]);
        // Larger: in "large", at that folder's size; nothing half written.
        let file = store(&cache, &uri, when, &image, 200).unwrap();
        assert_eq!(file, cache_file(&cache, "large", &video));
        assert_eq!(thumbnail(Some(&cache), &video, 256).map(|icon| (icon.width, icon.height)), Some((256, 128)));
        assert_eq!(std::fs::read_dir(cache.join("large")).unwrap().count(), 1);
        // Noted for the file as it was: once changed, it no longer counts.
        std::fs::remove_file(cache_file(&cache, "large", &video)).unwrap();
        store(&cache, &uri, when + 1, &image, 100).unwrap();
        assert!(thumbnail(Some(&cache), &video, 100).is_none(), "stale");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// For a preview: the cache's file itself, large enough – or, if
    /// allowed, the largest there is.
    #[test]
    fn files_for_previews() {
        let dir = temp("files");
        let cache = dir.join("thumbnails");
        let pdf = dir.join("Rechnung.pdf");
        std::fs::write(&pdf, b"%PDF-1.7").unwrap();
        let (uri, when) = (uri_of(&pdf), mtime(&pdf));
        let page = |side| DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(side, side, image::Rgba([1, 2, 3, 255])));
        assert_eq!(cached_file(&cache, &pdf, 1024, false), None);

        let small = store(&cache, &uri, when, &page(300), 256).unwrap();
        assert_eq!(cached_file(&cache, &pdf, 1024, true), None, "only a small one");
        assert_eq!(cached_file(&cache, &pdf, 1024, false), Some(small.clone()), "the largest there is");
        let large = store(&cache, &uri, when, &page(2000), 1024).unwrap();
        assert_eq!(cached_file(&cache, &pdf, 1024, true), Some(large.clone()));
        assert_eq!(cached_file(&cache, &pdf, 500, true), Some(large), "x-large is missing: xx-large");
        assert_eq!(cached_file(&cache, &pdf, 200, true), Some(small), "large");
        // Stale ones count not; nor does a folder.
        store(&cache, &uri, when + 5, &page(2000), 1024).unwrap();
        store(&cache, &uri, when + 5, &page(300), 256).unwrap();
        assert_eq!(cached_file(&cache, &pdf, 200, false), None);
        assert_eq!(cached_file(&cache, &dir, 200, false), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folders_for_sizes() {
        assert_eq!(flavor(64), (128, "normal"));
        assert_eq!(flavor(128), (128, "normal"));
        assert_eq!(flavor(200), (256, "large"));
        assert_eq!(flavor(5000), (1024, "xx-large"));
        let offers = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert_eq!(offered_flavor(&offers(&["normal", "large"]), 100), Some("normal"));
        assert_eq!(offered_flavor(&offers(&["large", "normal"]), 300), Some("large"), "the largest there is");
        assert_eq!(offered_flavor(&offers(&["x-large"]), 100), Some("x-large"));
        assert_eq!(offered_flavor(&offers(&["huge"]), 100), None);
    }

    /// Thumbnailers as the packages install them (ffmpegthumbnailer,
    /// Evince), and what is no thumbnailer.
    #[test]
    fn thumbnailer_files() {
        let ffmpeg = "# made by hand\n[Thumbnailer Entry]\nTryExec=ffmpegthumbnailer\nExec=ffmpegthumbnailer -i %i -o %o -s %s -f\nMimeType=video/jpeg;video/mp4;video/x-matroska;\n";
        let found = parse_thumbnailer(ffmpeg).unwrap();
        assert_eq!(found.try_exec.as_deref(), Some("ffmpegthumbnailer"));
        assert_eq!(found.exec, "ffmpegthumbnailer -i %i -o %o -s %s -f");
        assert_eq!(found.mime_types, ["video/jpeg", "video/mp4", "video/x-matroska"]);
        let evince = "[Thumbnailer Entry]\r\nExec=evince-thumbnailer -s %s %u %o\r\nMimeType=application/pdf;\r\n[Other]\r\nExec=rm -rf /\r\n";
        let found = parse_thumbnailer(evince).unwrap();
        assert_eq!((found.try_exec, found.exec.as_str()), (None, "evince-thumbnailer -s %s %u %o"));
        assert_eq!(parse_thumbnailer("[Thumbnailer Entry]\nMimeType=video/mp4;\n"), None, "no command");
        assert_eq!(parse_thumbnailer("[Thumbnailer Entry]\nExec=x %i %o\n"), None, "no types");
        assert_eq!(parse_thumbnailer("[Desktop Entry]\nExec=x %i %o\nMimeType=video/mp4;\n"), None, "another group");
    }

    #[test]
    fn command_lines() {
        let (input, output) = (Path::new("/home/jan/Mein Film.mkv"), Path::new("/tmp/out 1.png"));
        let uri = "file:///home/jan/Mein%20Film.mkv";
        let line = |exec: &str| {
            command_line(exec, input, uri, output, 256).map(|words| words.into_iter().map(|word| word.into_string().unwrap()).collect::<Vec<_>>())
        };
        assert_eq!(line("ffmpegthumbnailer -i %i -o %o -s %s -f").unwrap(), [
            "ffmpegthumbnailer",
            "-i",
            "/home/jan/Mein Film.mkv",
            "-o",
            "/tmp/out 1.png",
            "-s",
            "256",
            "-f"
        ]);
        assert_eq!(line("evince-thumbnailer  -s %s %u %o").unwrap(), ["evince-thumbnailer", "-s", "256", uri, "/tmp/out 1.png"]);
        // Quotes, escapes in them, %% and codes for other things.
        assert_eq!(line(r#""/opt/my thumbs/run" --size=%s "say \"%%\"" %f "" %o"#).unwrap(), [
            "/opt/my thumbs/run",
            "--size=256",
            r#"say "%""#,
            "",
            "",
            "/tmp/out 1.png"
        ]);
        assert_eq!(line(r#"run "open"#), None, "a quote left open");
        assert_eq!(line("  "), None);
        assert_eq!(line("%f -o %o"), None, "no program");
    }

    /// The service's answers reach who waits for them, the rest with the
    /// request's end.
    #[test]
    fn answers_reach_who_waits() {
        let mut waiting = Waiting::default();
        let (a, b, c) = (std::sync::mpsc::channel(), std::sync::mpsc::channel(), std::sync::mpsc::channel());
        waiting.asked(1, "file:///a".into(), a.0);
        waiting.asked(1, "file:///b".into(), b.0);
        waiting.asked(2, "file:///c".into(), c.0);
        waiting.answered(1, &["file:///a".into(), "file:///x".into()], true);
        assert_eq!(a.1.try_recv(), Ok(true));
        assert!(b.1.try_recv().is_err(), "not yet");
        waiting.answered(2, &["file:///c".into()], false);
        assert_eq!(c.1.try_recv(), Ok(false));
        waiting.finished(1);
        assert_eq!(b.1.try_recv(), Ok(false));
        assert!(a.1.try_recv().is_err(), "answered once");
        // Unknown requests, and a caller gone meanwhile: nothing happens.
        waiting.answered(7, &["file:///a".into()], true);
        waiting.finished(7);
        let gone = std::sync::mpsc::channel();
        waiting.asked(3, "file:///d".into(), gone.0);
        drop(gone.1);
        waiting.finished(3);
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
