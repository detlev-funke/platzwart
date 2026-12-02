//! Shell icons (`SHGetFileInfoW`) converted from `HICON` to RGBA8.

use std::ffi::OsStr;
use std::mem::size_of;
use std::path::Path;
use std::ptr;
use std::sync::Once;

use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, HDC, RGBQUAD,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_LINKOVERLAY, SHGFI_OPENICON, SHGFI_SMALLICON,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

use super::{com, path};
use crate::{Icon, IconSize};

/// Shell icons are at most 256 px; anything far bigger is garbage.
const MAX_DIMENSION: i32 = 4096;

pub(crate) fn icon_for_extension(ext: &str, size: IconSize) -> Option<Icon> {
    let ext = ext.strip_prefix('.').unwrap_or(ext);
    if ext.chars().any(|c| {
        c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return None;
    }
    let name = if ext.is_empty() {
        "file".to_owned()
    } else {
        format!("file.{ext}")
    };
    let name = path::wide_nul(OsStr::new(&name))?;
    shell_icon(
        &name,
        FILE_ATTRIBUTE_NORMAL,
        SHGFI_USEFILEATTRIBUTES | size_flag(size),
    )
}

pub(crate) fn icon_for_path(path: &Path, size: IconSize) -> Option<Icon> {
    let mut wide = path::shell_path(path).ok()?;
    wide.push(0);
    shell_icon(&wide, 0, SHGFI_LINKOVERLAY | size_flag(size))
}

pub(crate) fn folder_icon(size: IconSize, open: bool) -> Option<Icon> {
    let name = path::wide_nul(OsStr::new("folder"))?;
    let open = if open { SHGFI_OPENICON } else { 0 };
    shell_icon(
        &name,
        FILE_ATTRIBUTE_DIRECTORY,
        SHGFI_USEFILEATTRIBUTES | open | size_flag(size),
    )
}

fn size_flag(size: IconSize) -> u32 {
    match size {
        IconSize::Small => SHGFI_SMALLICON,
        IconSize::Large => SHGFI_LARGEICON,
    }
}

/// `SHGetFileInfoW(path, attributes, flags | SHGFI_ICON)`, converted to RGBA.
fn shell_icon(path: &[u16], attributes: u32, flags: u32) -> Option<Icon> {
    com::ensure_initialized();
    warm_up_once();
    let icon = shell_hicon(path, attributes, flags)?;
    hicon_to_icon(icon.0)
}

/// The shell creates its system image list lazily on the first icon request
/// in the process, and concurrent first requests race: `SHGetFileInfoW`
/// reports success but returns no icon. Make one cheap request alone before
/// any other.
fn warm_up_once() {
    static WARM_UP: Once = Once::new();
    WARM_UP.call_once(|| {
        let name: Vec<u16> = "file\0".encode_utf16().collect();
        let _ = shell_hicon(
            &name,
            FILE_ATTRIBUTE_NORMAL,
            SHGFI_USEFILEATTRIBUTES | SHGFI_SMALLICON,
        );
    });
}

/// `SHGetFileInfoW(path, attributes, flags | SHGFI_ICON)`; COM must be
/// initialized on the calling thread.
fn shell_hicon(path: &[u16], attributes: u32, flags: u32) -> Option<OwnedIcon> {
    debug_assert_eq!(path.last(), Some(&0), "path must be NUL-terminated");
    let mut info = SHFILEINFOW::default();
    // SAFETY: `path` is NUL-terminated UTF-16 and `info` is a writable
    // SHFILEINFOW whose exact size we pass.
    let ok = unsafe {
        SHGetFileInfoW(
            path.as_ptr(),
            attributes,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            flags | SHGFI_ICON,
        )
    };
    if info.hIcon.is_null() {
        return None;
    }
    // SHGFI_ICON hands us an icon we must destroy.
    let icon = OwnedIcon(info.hIcon);
    (ok != 0).then_some(icon)
}

/// Converts an icon to straight-alpha RGBA8. Does not take ownership of
/// `hicon`.
fn hicon_to_icon(hicon: HICON) -> Option<Icon> {
    let mut info = ICONINFO::default();
    // SAFETY: `hicon` is a valid icon handle; `info` is writable.
    if unsafe { GetIconInfo(hicon, &mut info) } == 0 {
        return None;
    }
    // GetIconInfo creates copies of both bitmaps that the caller must delete.
    let mask = OwnedBitmap(info.hbmMask);
    let color = OwnedBitmap(info.hbmColor);
    if mask.0.is_null() {
        return None;
    }
    let dc = MemoryDc::new()?;

    if color.0.is_null() {
        // Monochrome icon: the mask bitmap is twice as high, AND mask on top,
        // XOR mask below.
        let (width, double_height) = bitmap_size(mask.0)?;
        if double_height % 2 != 0 {
            return None;
        }
        let height = double_height / 2;
        let bits = read_mask(&dc, mask.0, width, double_height)?;
        let (and, xor) = bits.split_at(bits.len() / 2);
        return Some(Icon {
            width,
            height,
            rgba: compose_monochrome(and, xor),
        });
    }

    let (width, height) = bitmap_size(color.0)?;
    let mut pixels = read_bgra(&dc, color.0, width, height)?;
    if pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
        // No alpha channel (icon with < 32 bpp, or 32 bpp without alpha):
        // transparency comes from the AND mask.
        let transparent = read_mask(&dc, mask.0, width, height)?;
        apply_mask(&mut pixels, &transparent);
    }
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2); // BGRA -> RGBA
    }
    Some(Icon {
        width,
        height,
        rgba: pixels,
    })
}

/// A menu item's bitmap (32 bpp with premultiplied alpha, as menus use them)
/// as an icon; bitmaps without alpha are taken as opaque.
pub(crate) fn menu_bitmap_to_icon(bitmap: HBITMAP) -> Option<Icon> {
    let (width, height) = bitmap_size(bitmap)?;
    let dc = MemoryDc::new()?;
    let mut pixels = read_bgra(&dc, bitmap, width, height)?;
    let has_alpha = pixels.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    for px in pixels.as_chunks_mut::<4>().0 {
        if !has_alpha {
            px[3] = 255;
        } else if px[3] != 0 && px[3] != 255 {
            // Premultiplied -> straight alpha.
            let alpha = px[3] as u32;
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
        px.swap(0, 2); // BGRA -> RGBA
    }
    Some(Icon { width, height, rgba: pixels })
}

/// Width and (absolute) height of a GDI bitmap.
fn bitmap_size(bitmap: HBITMAP) -> Option<(u32, u32)> {
    let mut bm = BITMAP::default();
    // SAFETY: `bm` is a writable BITMAP and we pass its exact size.
    let written = unsafe { GetObjectW(bitmap, size_of::<BITMAP>() as i32, (&raw mut bm).cast()) };
    if written == 0 {
        return None;
    }
    let (width, height) = (bm.bmWidth, bm.bmHeight.checked_abs()?);
    if !(1..=MAX_DIMENSION).contains(&width) || !(1..=2 * MAX_DIMENSION).contains(&height) {
        return None;
    }
    Some((width as u32, height as u32))
}

/// Header for a top-down DIB of the given size and depth.
fn dib_header(width: u32, height: u32, bit_count: u16) -> BITMAPINFOHEADER {
    BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        biHeight: -(height as i32), // negative: top-down rows
        biPlanes: 1,
        biBitCount: bit_count,
        biCompression: BI_RGB,
        ..Default::default()
    }
}

/// The bitmap as 32-bit BGRA, top-down.
fn read_bgra(dc: &MemoryDc, bitmap: HBITMAP, width: u32, height: u32) -> Option<Vec<u8>> {
    let mut info = BITMAPINFO {
        bmiHeader: dib_header(width, height, 32),
        bmiColors: [RGBQUAD::default()],
    };
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    // SAFETY: `pixels` holds exactly `height` rows of `width` 4-byte pixels as
    // described by the header (32 bpp rows need no padding); a 32 bpp BI_RGB
    // request writes no color table. The bitmap is not selected into a DC.
    let lines = unsafe {
        GetDIBits(
            dc.0,
            bitmap,
            0,
            height,
            pixels.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    (lines == height as i32).then_some(pixels)
}

/// A (normally monochrome) bitmap as one `bool` per pixel, top-down,
/// `true` = white / bit set (for an AND mask: transparent).
fn read_mask(dc: &MemoryDc, bitmap: HBITMAP, width: u32, height: u32) -> Option<Vec<bool>> {
    /// BITMAPINFO with room for the two-entry color table of a 1 bpp DIB.
    #[repr(C)]
    struct MonoBitmapInfo {
        header: BITMAPINFOHEADER,
        colors: [RGBQUAD; 2],
    }
    let mut info = MonoBitmapInfo {
        header: dib_header(width, height, 1),
        colors: [RGBQUAD::default(); 2],
    };
    let (width, height) = (width as usize, height as usize);
    let stride = width.div_ceil(32) * 4; // 1 bpp rows, DWORD aligned
    let mut bits = vec![0u8; stride * height];
    // SAFETY: `bits` holds `height` DWORD-aligned 1 bpp rows as described by
    // the header; `MonoBitmapInfo` starts with the header like BITMAPINFO and
    // has room for the 2-entry color table GetDIBits writes for 1 bpp.
    let lines = unsafe {
        GetDIBits(
            dc.0,
            bitmap,
            0,
            height as u32,
            bits.as_mut_ptr().cast(),
            (&raw mut info).cast::<BITMAPINFO>(),
            DIB_RGB_COLORS,
        )
    };
    if lines != height as i32 {
        return None;
    }
    // Bits are indices into the color table; find out which index is white.
    let luminance = |c: RGBQUAD| u32::from(c.rgbRed) + u32::from(c.rgbGreen) + u32::from(c.rgbBlue);
    let white_bit = u8::from(luminance(info.colors[1]) >= luminance(info.colors[0]));

    let mut mask = Vec::with_capacity(width * height);
    for row in bits.chunks_exact(stride) {
        mask.extend((0..width).map(|x| (row[x / 8] >> (7 - x % 8)) & 1 == white_bit));
    }
    Some(mask)
}

/// Gives BGRA pixels without alpha channel the alpha of the AND mask
/// (`true` = transparent).
fn apply_mask(bgra: &mut [u8], transparent: &[bool]) {
    for (px, &transparent) in bgra.as_chunks_mut::<4>().0.iter_mut().zip(transparent) {
        if transparent {
            *px = [0, 0, 0, 0];
        } else {
            px[3] = 255;
        }
    }
}

/// RGBA for a monochrome icon from its AND and XOR masks.
fn compose_monochrome(and: &[bool], xor: &[bool]) -> Vec<u8> {
    and.iter()
        .zip(xor)
        .flat_map(|(&and, &xor)| match (and, xor) {
            (true, false) => [0, 0, 0, 0],         // transparent
            (false, false) => [0, 0, 0, 255],      // black
            (false, true) => [255, 255, 255, 255], // white
            (true, true) => [0, 0, 0, 255], // "invert screen": no RGBA equivalent, draw black
        })
        .collect()
}

struct OwnedIcon(HICON);

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        // SAFETY: we own this icon (from SHGFI_ICON or CreateIcon) and destroy
        // it exactly once.
        unsafe { DestroyIcon(self.0) };
    }
}

struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: bitmaps returned by GetIconInfo belong to the caller and
            // are not selected into any DC; deleted exactly once.
            unsafe { DeleteObject(self.0) };
        }
    }
}

/// A memory DC compatible with the screen, used as the reference DC for
/// `GetDIBits`.
struct MemoryDc(HDC);

impl MemoryDc {
    fn new() -> Option<Self> {
        // SAFETY: a null HDC asks for a memory DC compatible with the screen.
        let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
        (!dc.is_null()).then_some(Self(dc))
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: created by CreateCompatibleDC, no objects selected into it by
        // us, deleted exactly once.
        unsafe { DeleteDC(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::CreateIcon;

    const SIZE: usize = 16;

    /// Creates a 16 × 16 icon from raw AND / XOR bits.
    fn create_icon(bits_per_pixel: u8, and: &[u8], xor: &[u8]) -> OwnedIcon {
        // SAFETY: both buffers hold 16 rows in the WORD-aligned layout
        // CreateIcon expects for the given depth (checked by the callers).
        let icon = unsafe {
            CreateIcon(
                ptr::null_mut(),
                SIZE as i32,
                SIZE as i32,
                1,
                bits_per_pixel,
                and.as_ptr(),
                xor.as_ptr(),
            )
        };
        assert!(!icon.is_null(), "CreateIcon failed");
        OwnedIcon(icon)
    }

    /// AND mask (1 bpp, 2 bytes per row): left half transparent.
    fn left_half_transparent() -> Vec<u8> {
        [0xFF, 0x00].repeat(SIZE)
    }

    fn pixel(icon: &Icon, x: usize, y: usize) -> [u8; 4] {
        let i = (y * icon.width as usize + x) * 4;
        icon.rgba[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn color_icon_with_alpha_keeps_alpha() {
        // BGRA: red at alpha 128 everywhere.
        let xor = [0x00, 0x00, 0xFF, 0x80].repeat(SIZE * SIZE);
        let icon = create_icon(32, &left_half_transparent(), &xor);
        let icon = hicon_to_icon(icon.0).unwrap();
        assert_eq!((icon.width, icon.height), (16, 16));
        assert_eq!(icon.rgba.len(), SIZE * SIZE * 4);
        assert_eq!(pixel(&icon, 0, 0), [0xFF, 0x00, 0x00, 0x80]);
        assert_eq!(pixel(&icon, 15, 15), [0xFF, 0x00, 0x00, 0x80]);
    }

    #[test]
    fn color_icon_without_alpha_uses_mask() {
        // BGRA: blue, alpha 0 everywhere -> alpha must come from the AND mask.
        let xor = [0xFF, 0x00, 0x00, 0x00].repeat(SIZE * SIZE);
        let icon = create_icon(32, &left_half_transparent(), &xor);
        let icon = hicon_to_icon(icon.0).unwrap();
        assert_eq!((icon.width, icon.height), (16, 16));
        for y in 0..SIZE {
            assert_eq!(pixel(&icon, 3, y), [0, 0, 0, 0], "left half transparent");
            assert_eq!(
                pixel(&icon, 12, y),
                [0, 0, 0xFF, 0xFF],
                "right half opaque blue"
            );
        }
    }

    #[test]
    fn monochrome_icon() {
        // Rows 0..8 opaque, rows 8..16 transparent; XOR white in rows 0..4.
        let and: Vec<u8> = (0..SIZE)
            .flat_map(|y| if y < 8 { [0x00, 0x00] } else { [0xFF, 0xFF] })
            .collect();
        let xor: Vec<u8> = (0..SIZE)
            .flat_map(|y| if y < 4 { [0xFF, 0xFF] } else { [0x00, 0x00] })
            .collect();
        let icon = create_icon(1, &and, &xor);
        let icon = hicon_to_icon(icon.0).unwrap();
        assert_eq!((icon.width, icon.height), (16, 16));
        assert_eq!(pixel(&icon, 5, 1), [255, 255, 255, 255]);
        assert_eq!(pixel(&icon, 5, 6), [0, 0, 0, 255]);
        assert_eq!(pixel(&icon, 5, 12), [0, 0, 0, 0]);
    }
}
