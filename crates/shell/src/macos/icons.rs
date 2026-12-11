//! Icons as the Finder shows them (NSWorkspace) and pictures of files
//! (Quick Look's thumbnails), drawn into RGBA with CoreGraphics.

use std::path::Path;

use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSImage, NSWorkspace};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGInterpolationQuality};
use objc2_foundation::{NSBundle, NSPoint, NSRect, NSSize, NSString};
use objc2_uniform_type_identifiers::{UTType, UTTypeData, UTTypeFolder};

use crate::{Icon, IconSize};

/// Pixels for a size: the views draw small icons at 16 points, so 32 keeps
/// them sharp on Retina screens (as on Linux).
fn pixels(size: IconSize) -> u32 {
    match size {
        IconSize::Small => 32,
        IconSize::Large => 64,
    }
}

pub(crate) fn icon_for_extension(ext: &str, size: IconSize) -> Option<Icon> {
    let ext = ext.trim_start_matches('.');
    if ext.contains(['/', '\0']) {
        return None;
    }
    autoreleasepool(|_| {
        let found = (!ext.is_empty()).then(|| UTType::typeWithFilenameExtension(&NSString::from_str(&ext.to_lowercase()))).flatten();
        // SAFETY: statics the framework defines.
        let kind: &UTType = found.as_deref().unwrap_or(unsafe { UTTypeData });
        square(&NSWorkspace::sharedWorkspace().iconForContentType(kind), pixels(size))
    })
}

pub(crate) fn folder_icon(size: IconSize, _open: bool) -> Option<Icon> {
    // SAFETY: a static the framework defines.
    autoreleasepool(|_| square(&NSWorkspace::sharedWorkspace().iconForContentType(unsafe { UTTypeFolder }), pixels(size)))
}

pub(crate) fn icon_for_path(path: &Path, size: IconSize) -> Option<Icon> {
    icon_at(path, pixels(size))
}

/// The icon of what is at `path` at `size` pixels: an app's own, a drive's,
/// a folder's with a picture of its own, a file's by its type.
pub(crate) fn icon_at(path: &Path, size: u32) -> Option<Icon> {
    let path = std::path::absolute(path).ok()?;
    std::fs::symlink_metadata(&path).ok()?;
    let path = path.to_str()?;
    autoreleasepool(|_| square(&NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(path)), size))
}

/// An app's name: its bundle's display name, else its bundle name.
pub(crate) fn program_name(path: &Path) -> Option<String> {
    let path = std::path::absolute(path).ok()?;
    let path = path.to_str()?;
    autoreleasepool(|_| {
        let bundle = NSBundle::bundleWithPath(&NSString::from_str(path))?;
        ["CFBundleDisplayName", "CFBundleName"].into_iter().find_map(|key| {
            let value = bundle.objectForInfoDictionaryKey(&NSString::from_str(key))?;
            let name = value.downcast::<NSString>().ok()?.to_string();
            (!name.trim().is_empty()).then_some(name)
        })
    })
}

/// `image` drawn into a `size` square.
fn square(image: &NSImage, size: u32) -> Option<Icon> {
    let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(f64::from(size), f64::from(size)));
    // SAFETY: a valid rect; no context and no hints.
    let picture = unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
    rgba(&picture, size, size)
}

/// `picture` drawn into `width` × `height` pixels, RGBA with straight alpha.
pub(super) fn rgba(picture: &CGImage, width: u32, height: u32) -> Option<Icon> {
    if width == 0 || height == 0 {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let mut pixels = vec![0u8; w * h * 4];
    let space = CGColorSpace::new_device_rgb()?;
    // SAFETY: `pixels` holds `h` rows of `w * 4` bytes and outlives the
    // context, which is dropped before they are read.
    let context = unsafe { CGBitmapContextCreate(pixels.as_mut_ptr().cast(), w, h, 8, w * 4, Some(&space), CGImageAlphaInfo::PremultipliedLast.0) }?;
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    CGContext::draw_image(Some(&context), CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(f64::from(width), f64::from(height))), Some(picture));
    drop(context);
    crate::pictures::unpremultiply(&mut pixels);
    Some(Icon { width, height, rgba: pixels })
}

/// A picture's size in pixels.
pub(super) fn size_of(picture: &CGImage) -> (u32, u32) {
    let side = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    (side(CGImage::width(Some(picture))), side(CGImage::height(Some(picture))))
}

