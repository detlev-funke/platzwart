//! File lists on the clipboard in Explorer's format (`CF_HDROP` +
//! `"Preferred DropEffect"`).

use std::ffi::OsString;
use std::io;
use std::marker::PhantomData;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr;
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
};
use windows_sys::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};

use super::path;
use crate::ClipboardFiles;

const CF_HDROP_FORMAT: u32 = CF_HDROP as u32;

// The DROPFILES header we serialize by hand below.
const _: () = assert!(size_of::<DROPFILES>() == 20);

pub(crate) fn copy_files_to_clipboard(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    if paths.is_empty() {
        return Err(path::invalid_input("no files to put on the clipboard"));
    }
    let drop_files = GlobalMem::from_bytes(&drop_files_bytes(paths)?)?;
    let effect = if cut {
        DROPEFFECT_MOVE
    } else {
        // What Explorer offers for "Copy".
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    let effect = GlobalMem::from_bytes(&effect.to_ne_bytes())?;
    let effect_format = preferred_drop_effect_format()?;

    let clipboard = Clipboard::open()?;
    // SAFETY: the clipboard is open on this thread (`clipboard`).
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error());
    }
    drop_files.into_clipboard(&clipboard, CF_HDROP_FORMAT)?;
    effect.into_clipboard(&clipboard, effect_format)?;
    Ok(())
}

pub(crate) fn files_from_clipboard() -> Option<ClipboardFiles> {
    // SAFETY: plain query without preconditions.
    if unsafe { IsClipboardFormatAvailable(CF_HDROP_FORMAT) } == 0 {
        return None;
    }
    let clipboard = Clipboard::open().ok()?;
    // SAFETY: the clipboard is open; the handle belongs to the clipboard and
    // stays valid until it is closed (after we are done with it).
    let hdrop = unsafe { GetClipboardData(CF_HDROP_FORMAT) };
    if hdrop.is_null() {
        return None;
    }
    // SAFETY: a CF_HDROP clipboard handle is an HDROP (global DROPFILES block).
    let paths = unsafe { paths_from_hdrop(hdrop) };
    if paths.is_empty() {
        return None;
    }
    let cut = preferred_drop_effect_format()
        .ok()
        .and_then(|format| read_dword(&clipboard, format))
        .is_some_and(|effect| effect & DROPEFFECT_MOVE != 0 && effect & DROPEFFECT_COPY == 0);
    Some(ClipboardFiles { paths, cut })
}

pub(crate) fn clear_file_clipboard() -> io::Result<bool> {
    // SAFETY: plain query without preconditions.
    if unsafe { IsClipboardFormatAvailable(CF_HDROP_FORMAT) } == 0 {
        return Ok(false);
    }
    let _clipboard = Clipboard::open()?;
    // Check again now that we hold the clipboard: it may have changed.
    // SAFETY: plain query without preconditions.
    if unsafe { IsClipboardFormatAvailable(CF_HDROP_FORMAT) } == 0 {
        return Ok(false);
    }
    // SAFETY: the clipboard is open on this thread (`_clipboard`).
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(true)
}

/// A `DROPFILES` block: the 20-byte header followed by the NUL-terminated
/// wide paths and a final NUL.
fn drop_files_bytes(paths: &[PathBuf]) -> io::Result<Vec<u8>> {
    let header_size = size_of::<DROPFILES>();
    let mut bytes = Vec::with_capacity(header_size + 2 + paths.len() * 64);
    bytes.extend_from_slice(&(header_size as u32).to_ne_bytes()); // pFiles: offset of the list
    bytes.extend_from_slice(&0i32.to_ne_bytes()); // pt.x
    bytes.extend_from_slice(&0i32.to_ne_bytes()); // pt.y
    bytes.extend_from_slice(&0i32.to_ne_bytes()); // fNC
    bytes.extend_from_slice(&1i32.to_ne_bytes()); // fWide: UTF-16 paths
    debug_assert_eq!(bytes.len(), header_size);
    for path in paths {
        for unit in path::shell_path(path)? {
            bytes.extend_from_slice(&unit.to_ne_bytes());
        }
        bytes.extend_from_slice(&0u16.to_ne_bytes());
    }
    bytes.extend_from_slice(&0u16.to_ne_bytes());
    Ok(bytes)
}

/// The paths in an HDROP.
///
/// # Safety
///
/// `hdrop` must be a valid HDROP (a global memory block holding `DROPFILES`)
/// for the duration of the call.
unsafe fn paths_from_hdrop(hdrop: HDROP) -> Vec<PathBuf> {
    // SAFETY: valid HDROP (caller); index 0xFFFFFFFF asks for the file count.
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, ptr::null_mut(), 0) };
    let mut paths = Vec::with_capacity(count as usize);
    for index in 0..count {
        // SAFETY: valid HDROP; a null buffer asks for the length in
        // characters, without the terminator.
        let len = unsafe { DragQueryFileW(hdrop, index, ptr::null_mut(), 0) };
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len as usize + 1];
        // SAFETY: `buf` has room for `len` characters plus the terminator,
        // and we pass exactly its length.
        let copied = unsafe { DragQueryFileW(hdrop, index, buf.as_mut_ptr(), buf.len() as u32) };
        buf.truncate(copied as usize);
        if !buf.is_empty() {
            paths.push(PathBuf::from(OsString::from_wide(&buf)));
        }
    }
    paths
}

fn preferred_drop_effect_format() -> io::Result<u32> {
    let name: Vec<u16> = "Preferred DropEffect\0".encode_utf16().collect();
    // SAFETY: `name` is a NUL-terminated UTF-16 string.
    let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    if format == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(format)
    }
}

/// The first four bytes of an HGLOBAL clipboard format, e.g. a drop effect.
fn read_dword(_open: &Clipboard, format: u32) -> Option<u32> {
    // SAFETY: plain query without preconditions.
    if unsafe { IsClipboardFormatAvailable(format) } == 0 {
        return None;
    }
    // SAFETY: the clipboard is open (`_open`); the handle belongs to the
    // clipboard and stays valid while it is open.
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: drop-effect formats are HGLOBAL memory blocks.
    if unsafe { GlobalSize(handle) } < size_of::<u32>() {
        return None;
    }
    // SAFETY: as above; GlobalLock returns null or a pointer to the block.
    let data = unsafe { GlobalLock(handle) };
    if data.is_null() {
        return None;
    }
    // SAFETY: the block holds at least four bytes (checked above); the
    // pointer may be unaligned.
    let value = unsafe { data.cast::<u32>().read_unaligned() };
    // SAFETY: balances the GlobalLock above.
    unsafe { GlobalUnlock(handle) };
    Some(value)
}

/// The open clipboard; closed on drop. Not `Send`: the clipboard must be
/// closed by the thread that opened it.
struct Clipboard(PhantomData<*const ()>);

impl Clipboard {
    /// Opens the clipboard, retrying for a while if another process holds
    /// it (they usually do only for a few milliseconds).
    fn open() -> io::Result<Self> {
        const ATTEMPTS: u64 = 10;
        let mut attempt = 0;
        loop {
            // SAFETY: a null owner window is allowed (the clipboard is then
            // associated with the current task).
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                return Ok(Self(PhantomData));
            }
            let error = io::Error::last_os_error();
            attempt += 1;
            if attempt == ATTEMPTS {
                return Err(error);
            }
            thread::sleep(Duration::from_millis(10 * attempt));
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: we opened the clipboard on this thread (`Clipboard` is not
        // `Send`) and close it exactly once.
        unsafe { CloseClipboard() };
    }
}

/// A movable global memory block we own until it is handed to the
/// clipboard.
struct GlobalMem(HGLOBAL);

impl GlobalMem {
    fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        // SAFETY: plain allocation; the result is checked for null.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mem = Self(handle);
        // SAFETY: `handle` is a live movable block.
        let data = unsafe { GlobalLock(handle) };
        if data.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the block holds at least `bytes.len()` bytes and does not
        // overlap `bytes`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len()) };
        // SAFETY: balances the GlobalLock above (returns 0 once unlocked,
        // which is not an error).
        unsafe { GlobalUnlock(handle) };
        Ok(mem)
    }

    /// Hands the block to the clipboard, which owns it from then on.
    fn into_clipboard(self, _open: &Clipboard, format: u32) -> io::Result<()> {
        // SAFETY: the clipboard is open and was emptied by us (`_open`); the
        // block is an unlocked GMEM_MOVEABLE allocation.
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            let error = io::Error::last_os_error();
            drop(self); // still ours: free it
            return Err(error);
        }
        std::mem::forget(self); // owned by the system now
        Ok(())
    }
}

impl Drop for GlobalMem {
    fn drop(&mut self) {
        // SAFETY: the block is still ours (not handed to the clipboard) and
        // unlocked; freed exactly once.
        unsafe { GlobalFree(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds the CF_HDROP block in memory and reads it back with the
    /// shell's own parser — without touching the real clipboard.
    #[test]
    fn drop_files_roundtrip_without_clipboard() {
        let paths = vec![
            PathBuf::from(r"C:\Temp\a.txt"),
            PathBuf::from(r"C:\Temp\Ünïcødé folder\b 🦀.bin"),
            PathBuf::from(r"\\?\C:\Temp\verbatim"),
            PathBuf::from(r"C:\Temp\dir\"),
        ];
        let mem = GlobalMem::from_bytes(&drop_files_bytes(&paths).unwrap()).unwrap();
        // SAFETY: `mem` is a global block holding a well-formed DROPFILES.
        let read = unsafe { paths_from_hdrop(mem.0) };
        assert_eq!(
            read,
            vec![
                PathBuf::from(r"C:\Temp\a.txt"),
                PathBuf::from(r"C:\Temp\Ünïcødé folder\b 🦀.bin"),
                PathBuf::from(r"C:\Temp\verbatim"),
                PathBuf::from(r"C:\Temp\dir"),
            ]
        );
    }

    #[test]
    fn relative_paths_become_absolute() {
        let bytes = drop_files_bytes(&[PathBuf::from("relative.txt")]).unwrap();
        let mem = GlobalMem::from_bytes(&bytes).unwrap();
        // SAFETY: `mem` is a global block holding a well-formed DROPFILES.
        let read = unsafe { paths_from_hdrop(mem.0) };
        assert_eq!(read.len(), 1);
        assert!(read[0].is_absolute());
        assert!(read[0].ends_with("relative.txt"));
    }

    #[test]
    fn empty_list_is_rejected_before_touching_the_clipboard() {
        let err = copy_files_to_clipboard(&[], false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
