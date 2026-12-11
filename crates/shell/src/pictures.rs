//! What the macOS backend's pictures need besides AppKit: pixels drawn
//! with premultiplied alpha (as CoreGraphics draws them) made straight, as
//! [`crate::Icon`] holds them; a thumbnail's size; the name of a preview
//! kept in the cache; where the preview's view goes in the window.
//! Compiled for its tests everywhere.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::Path;
use std::time::Duration;

/// RGBA pixels with premultiplied alpha to straight alpha, in place.
pub(crate) fn unpremultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        // Opaque: as it is; clear: nothing to bring back.
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

/// A picture of `width` × `height` fitted into a `size` square, its
/// proportions kept: made smaller where it is larger, never larger.
pub(crate) fn fitted(width: u32, height: u32, size: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= size || longest == 0 {
        return (width.max(1), height.max(1));
    }
    let scale = |side: u32| ((u64::from(side) * u64::from(size) + u64::from(longest) / 2) / u64::from(longest)).max(1) as u32;
    (scale(width), scale(height))
}

/// The name of a preview of the file at `path`, changed at `changed`
/// (since 1970), `size` pixels: FNV-1a (64 bits) of all three, so another
/// change, another name.
pub(crate) fn cache_name(path: &Path, changed: Duration, size: u32) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut feed = |bytes: &[u8]| {
        for &byte in bytes {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(path.as_os_str().as_encoded_bytes());
    feed(&changed.as_secs().to_le_bytes());
    feed(&changed.subsec_nanos().to_le_bytes());
    feed(&size.to_le_bytes());
    format!("{hash:016x}")
}

/// Where the preview's view goes in the window's view: `rect` (left, top,
/// width, height in pixels, from the top) in points of a view `height`
/// points high, whose y counts up from the bottom unless it is `flipped`.
pub(crate) fn view_frame(rect: (i32, i32, i32, i32), scale: f64, height: f64, flipped: bool) -> (f64, f64, f64, f64) {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let (left, top, width, tall) = (f64::from(rect.0) / scale, f64::from(rect.1) / scale, f64::from(rect.2) / scale, f64::from(rect.3) / scale);
    let y = if flipped { top } else { height - top - tall };
    (left, y, width, tall)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::{cache_name, fitted, unpremultiply, view_frame};

    /// Pixels to points; from the top, or from the bottom as AppKit counts.
    #[test]
    fn where_the_preview_goes() {
        assert_eq!(view_frame((800, 100, 600, 1000), 2.0, 700.0, false), (400.0, 150.0, 300.0, 500.0));
        assert_eq!(view_frame((800, 100, 600, 1000), 2.0, 700.0, true), (400.0, 50.0, 300.0, 500.0));
        assert_eq!(view_frame((10, 20, 30, 40), 0.0, 100.0, true), (10.0, 20.0, 30.0, 40.0));
    }

    /// Half transparent red, drawn as half red, is red again; opaque and
    /// clear pixels stay as they are; a channel above its alpha (rounding)
    /// stays within a byte.
    #[test]
    fn straight_again() {
        let mut pixels = [128, 0, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0, 200, 0, 0, 100];
        unpremultiply(&mut pixels);
        assert_eq!(pixels, [255, 0, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0, 255, 0, 0, 100]);
    }

    /// Larger pictures shrink into the square, proportions kept; smaller
    /// ones stay; no side becomes 0.
    #[test]
    fn into_the_square() {
        assert_eq!(fitted(1024, 768, 256), (256, 192));
        assert_eq!(fitted(300, 1200, 256), (64, 256));
        assert_eq!(fitted(100, 50, 256), (100, 50));
        assert_eq!(fitted(4000, 1, 256), (256, 1));
        assert_eq!(fitted(0, 0, 256), (1, 1));
    }

    /// The same file, time and size: the same name; another of them,
    /// another name.
    #[test]
    fn names_by_file_time_and_size() {
        let (file, time) = (Path::new("/Users/a/report.pdf"), Duration::new(1_700_000_000, 5));
        let name = cache_name(file, time, 512);
        assert_eq!(name.len(), 16);
        assert_eq!(name, cache_name(file, time, 512));
        assert_ne!(name, cache_name(file, time + Duration::from_nanos(1), 512));
        assert_ne!(name, cache_name(file, time, 256));
        assert_ne!(name, cache_name(Path::new("/Users/a/report2.pdf"), time, 512));
    }
}
