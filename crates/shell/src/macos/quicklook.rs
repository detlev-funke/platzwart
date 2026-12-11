//! Pictures of files as the Finder shows them in its large views: Quick
//! Look's thumbnails (QLThumbnailGenerator) – the first page of a PDF or a
//! document, a frame of a video, a photo … – made by the thumbnail
//! extensions installed for each type, else the file's icon.

use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::msg_send;
use objc2_core_foundation::CGSize;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSUInteger, NSURL};

use crate::Icon;

#[link(name = "QuickLookThumbnailing", kind = "framework")]
unsafe extern "C" {}

/// `QLThumbnailGenerationRequestRepresentationTypes`: a thumbnail, or a
/// quicker one of lower quality – not the icon (that is NSWorkspace's).
const LOW_QUALITY_THUMBNAIL: NSUInteger = 1 << 1;
const THUMBNAIL: NSUInteger = 1 << 2;

/// How long a thumbnail extension may take.
const WAIT: Duration = Duration::from_secs(10);

pub(crate) fn thumbnail(path: &Path, size: u32, only_thumbnail: bool) -> Option<Icon> {
    quick_look(path, size).or_else(|| (!only_thumbnail).then(|| super::icons::icon_at(path, size)).flatten())
}

/// A picture to preview what has no other preview: Quick Look's thumbnail
/// at `size` as a PNG file in `~/Library/Caches/Platzwart/previews`, kept
/// while the file is not changed.
pub(crate) fn thumbnail_file(path: &Path, size: u32) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let changed = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    let cache = PathBuf::from(std::env::var_os("HOME")?).join("Library/Caches/Platzwart/previews");
    let file = cache.join(format!("{}.png", crate::pictures::cache_name(&path, changed, size)));
    if file.is_file() {
        return Some(file);
    }
    let picture = quick_look(&path, size)?;
    store(&cache, &file, &picture).ok()?;
    Some(file)
}

/// `picture` as a PNG file at `file`: written aside and renamed, so a
/// half-written one is never found.
fn store(cache: &Path, file: &Path, picture: &Icon) -> io::Result<()> {
    std::fs::create_dir_all(cache)?;
    let aside = file.with_extension(format!("{}.part", std::process::id()));
    let written = (|| {
        let mut encoder = png::Encoder::new(BufWriter::new(std::fs::File::create(&aside)?), picture.width, picture.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer.write_image_data(&picture.rgba).map_err(io::Error::other)?;
        writer.finish().map_err(io::Error::other)
    })();
    match written.and_then(|()| std::fs::rename(&aside, file)) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&aside);
            Err(err)
        }
    }
}

/// Quick Look's thumbnail of the file, fitted into a `size` square; `None`
/// where no extension makes one (or it takes longer than [`WAIT`]).
fn quick_look(path: &Path, size: u32) -> Option<Icon> {
    let path = std::path::absolute(path).ok()?;
    std::fs::symlink_metadata(&path).ok()?;
    let generator_class = AnyClass::get(c"QLThumbnailGenerator")?;
    let request_class = AnyClass::get(c"QLThumbnailGenerationRequest")?;
    let (sender, answer) = mpsc::sync_channel::<Option<Icon>>(1);
    autoreleasepool(|_| {
        let url = NSURL::from_file_path(&path)?;
        let side = f64::from(size);
        // SAFETY: the classes and selectors of QuickLookThumbnailing (macOS
        // 10.15), their arguments of the types the headers declare.
        let request: Option<Retained<AnyObject>> = unsafe {
            let request: Allocated<AnyObject> = msg_send![request_class, alloc];
            msg_send![request, initWithFileAtURL: &*url, size: CGSize::new(side, side), scale: 1.0_f64, representationTypes: THUMBNAIL | LOW_QUALITY_THUMBNAIL]
        };
        let request = request?;
        // SAFETY: as above.
        let generator: Option<Retained<AnyObject>> = unsafe { msg_send![generator_class, sharedGenerator] };
        let generator = generator?;
        let handler = RcBlock::new(move |representation: *mut AnyObject, _error: *mut AnyObject| {
            let picture = (!representation.is_null()).then(|| {
                // SAFETY: a QLThumbnailRepresentation, alive while the
                // handler runs; its CGImage too.
                let image: *const CGImage = unsafe { msg_send![representation, CGImage] };
                // SAFETY: null or a valid CGImage, see above.
                let image = unsafe { image.as_ref() }?;
                let (width, height) = super::icons::size_of(image);
                let (width, height) = crate::pictures::fitted(width, height, size);
                super::icons::rgba(image, width, height)
            });
            let _ = sender.try_send(picture.flatten());
        });
        // SAFETY: as above; the generator keeps the handler until it ran.
        let () = unsafe { msg_send![&*generator, generateBestRepresentationForRequest: &*request, completionHandler: &*handler] };
        Some(())
    })?;
    answer.recv_timeout(WAIT).ok().flatten()
}
