//! The Trash on macOS: through the Finder where Platzwart may control it
//! (so its own "Put Back" works too), else without it – NSFileManager
//! moves to the Trash and tells where each landed, and undo moves them
//! back by name. Once the Finder said no, it is not asked again in this
//! session.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSFileManager, NSURL};

use crate::finder;

/// The Finder refused to Platzwart in this session.
static FINDER_REFUSED: AtomicBool = AtomicBool::new(false);

/// `result`, unless it is the Finder's refusal: then `None`, and it is
/// not asked again.
fn unless_refused<T>(result: io::Result<T>) -> Option<io::Result<T>> {
    match result {
        Err(err) if finder::not_allowed(&err) => {
            FINDER_REFUSED.store(true, Ordering::Relaxed);
            None
        }
        result => Some(result),
    }
}

/// Moves `paths` to the Trash and tells where each went, in the same order.
pub(crate) fn trash(paths: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    if !FINDER_REFUSED.load(Ordering::Relaxed)
        && let Some(result) = unless_refused(finder::trash(paths))
    {
        return result;
    }
    let mut places = Vec::with_capacity(paths.len());
    for path in paths {
        match trash_one(path) {
            Ok(place) => places.push(place),
            Err(err) => {
                // All or none, as with the Finder: what went goes back.
                for (place, was) in places.iter().zip(paths) {
                    let _ = rename_no_replace(place, was);
                }
                return Err(io::Error::new(err.kind(), format!("{}: {err}", path.display())));
            }
        }
    }
    Ok(places)
}

/// Moves `path` to its volume's Trash; where it is now.
fn trash_one(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    autoreleasepool(|_| {
        let url = NSURL::from_file_path(&path).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file URL"))?;
        let mut landed = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut landed))
            .map_err(|err| io::Error::other(err.localizedDescription().to_string()))?;
        landed.and_then(|url| url.to_file_path()).ok_or_else(|| io::Error::other("the system did not tell where it went in the Trash"))
    })
}

/// Takes entries back out of the Trash: `(where in the Trash, where it
/// was)` each. Goes on past what fails and tells the first failure.
pub(crate) fn put_back(pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    if !FINDER_REFUSED.load(Ordering::Relaxed)
        && let Some(result) = unless_refused(finder::put_back(pairs))
    {
        return result;
    }
    let mut first = None;
    for (place, was) in pairs {
        if let Err(err) = rename_no_replace(place, was) {
            let err = if err.kind() == io::ErrorKind::PermissionDenied {
                // macOS keeps the Trash from other programs than the Finder.
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "macOS keeps the Trash from Platzwart – allow it to control the Finder in System Settings › Privacy & Security › Automation",
                )
            } else {
                err
            };
            first.get_or_insert_with(|| io::Error::new(err.kind(), format!("{}: {err}", was.display())));
        }
    }
    first.map_or(Ok(()), Err)
}

/// Renames `from` to `to` unless `to` is there: in one step
/// (`renamex_np`, `RENAME_EXCL`). Another case of the same name – the same
/// entry, where the file system does not tell case apart – is renamed.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let c_path = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a NUL in the name"));
    let (from_c, to_c) = (c_path(from)?, c_path(to)?);
    // SAFETY: two NUL-terminated paths, read during the call only.
    if unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) } == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::AlreadyExists && same_entry(from, to) {
        return std::fs::rename(from, to);
    }
    Err(err)
}

/// Whether both paths name one entry (one written in another case).
fn same_entry(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}
