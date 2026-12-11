//! The file clipboard: the general pasteboard, files as `public.file-url`
//! items – what the Finder puts there on Cmd+C and takes on Cmd+V. A cut
//! is Platzwart's alone (the Finder has none): the first item also carries
//! [`CUT`], and a paste in Platzwart moves – in the Finder ⌥⌘V does.

use std::io;
use std::path::PathBuf;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSString, NSURL};

use crate::{ClipboardFiles, ClipboardFormat};

/// The type that marks files cut in Platzwart.
const CUT: &str = "de.detlevfunke.platzwart.cut";

pub(crate) fn copy_files_to_clipboard(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    if paths.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no files to put on the clipboard"));
    }
    let mut urls = Vec::with_capacity(paths.len());
    for path in paths {
        let path = std::path::absolute(path)?;
        let url = NSURL::from_file_path(&path)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{} is no path for the clipboard", path.display())))?;
        urls.push(ProtocolObject::<dyn NSPasteboardWriting>::from_retained(url));
    }
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        if !board.writeObjects(&NSArray::from_retained_slice(&urls)) {
            return Err(io::Error::other("the pasteboard took no files"));
        }
        if cut {
            board.setString_forType(&NSString::from_str("1"), &NSString::from_str(CUT));
        }
        Ok(())
    })
}

pub(crate) fn files_from_clipboard() -> Option<ClipboardFiles> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        let items = board.pasteboardItems()?;
        let mut paths = Vec::new();
        let mut cut = false;
        for (ix, item) in items.iter().enumerate() {
            // SAFETY: a static NSString the framework defines.
            let file_url = unsafe { NSPasteboardTypeFileURL };
            let Some(text) = item.stringForType(file_url) else { continue };
            // A file reference URL (file:///.file/id=…) as a path one.
            let url = NSURL::URLWithString(&text).and_then(|url| url.filePathURL());
            if let Some(path) = url.and_then(|url| url.to_file_path()) {
                paths.push(path);
            }
            if ix == 0 {
                cut = item.stringForType(&NSString::from_str(CUT)).is_some();
            }
        }
        (!paths.is_empty()).then_some(ClipboardFiles { paths, cut })
    })
}

pub(crate) fn clipboard_sequence() -> u32 {
    // Only its changes matter: the low bits do.
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as u32)
}

pub(crate) fn clear_file_clipboard() -> io::Result<bool> {
    if files_from_clipboard().is_none() {
        return Ok(false);
    }
    autoreleasepool(|_| NSPasteboard::generalPasteboard().clearContents());
    Ok(true)
}

/// The types of the pasteboard's first item, by their names (UTIs:
/// `public.utf8-plain-text`, `public.png` …); a type's number is its
/// name's hash, so it stays the same while the content does.
pub(crate) fn clipboard_formats() -> io::Result<Vec<ClipboardFormat>> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        let Some(types) = board.types() else { return Ok(Vec::new()) };
        Ok(types
            .iter()
            .map(|kind| {
                let name = kind.to_string();
                let size = board.dataForType(&kind).map(|data| data.len());
                ClipboardFormat { id: format_id(&name), name, size }
            })
            .collect())
    })
}

pub(crate) fn clipboard_data(format: u32, limit: usize) -> io::Result<Vec<u8>> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        let kind = board
            .types()
            .and_then(|types| types.iter().find(|kind| format_id(&kind.to_string()) == format))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the clipboard no longer holds this form"))?;
        let data: Retained<_> = board.dataForType(&kind).ok_or_else(|| io::Error::other("the program that owns the clipboard gave nothing"))?;
        let mut bytes = data.to_vec();
        bytes.truncate(limit);
        Ok(bytes)
    })
}

/// A type's number: FNV-1a of its name.
fn format_id(name: &str) -> u32 {
    name.bytes().fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

#[cfg(test)]
mod tests {
    use super::format_id;

    /// The same name, the same number; another name, another one.
    #[test]
    fn numbers_by_name() {
        assert_eq!(format_id("public.png"), format_id("public.png"));
        assert_ne!(format_id("public.png"), format_id("public.utf8-plain-text"));
        assert_eq!(format_id(""), 0x811c_9dc5);
    }
}
