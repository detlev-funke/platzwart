//! Write phase: one module per archive format, sharing [`Ctx`].

pub(crate) mod sevenz;
pub(crate) mod tar;
pub(crate) mod zip;

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::source::Source;
use crate::walk::Item;
use crate::{ArchiveError, Progress};

/// State shared by the format writers: progress, the summary counters and skipped files.
pub(crate) struct Ctx<'a> {
    pub progress: &'a Progress,
    output: &'a Path,
    pub skipped: Vec<(PathBuf, String)>,
    pub files: u64,
    pub bytes_in: u64,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(
        progress: &'a Progress,
        output: &'a Path,
        skipped: Vec<(PathBuf, String)>,
    ) -> Self {
        Self {
            progress,
            output,
            skipped,
            files: 0,
            bytes_in: 0,
        }
    }

    /// An error while writing the archive. Reported as `Cancelled` when cancellation was
    /// requested, because the writer may have failed as a consequence of it.
    pub(crate) fn output_error(&self, err: io::Error) -> ArchiveError {
        if self.progress.is_cancelled() {
            ArchiveError::Cancelled
        } else {
            ArchiveError::Io(self.output.to_owned(), err)
        }
    }

    /// A non-I/O error from an archive library.
    pub(crate) fn library_error(&self, msg: String) -> ArchiveError {
        if self.progress.is_cancelled() {
            ArchiveError::Cancelled
        } else {
            ArchiveError::Archive(msg)
        }
    }

    /// Opens a file for archiving; on failure it is recorded as skipped and `None` returned.
    pub(crate) fn open(&mut self, item: &Item) -> Option<Source> {
        self.progress.set_current(item.name.clone());
        match Source::open(&item.path) {
            Ok(source) => Some(source),
            Err(err) => {
                self.skip_file(item, 0, err.to_string());
                None
            }
        }
    }

    /// Records a file as skipped after `read` of its bytes were counted as progress.
    pub(crate) fn skip_file(&mut self, item: &Item, read: u64, reason: String) {
        self.progress.finish_file(item.size, read);
        self.skipped.push((item.path.clone(), reason));
    }

    /// Records a file as stored and finishes its progress.
    pub(crate) fn file_done(&mut self, item: &Item, read: u64) {
        self.progress.finish_file(item.size, read);
        self.count_stored(read);
    }

    /// Counts a stored file whose progress was already finished.
    pub(crate) fn count_stored(&mut self, read: u64) {
        self.files += 1;
        self.bytes_in += read;
    }

    /// Adds a note about a stored file (it changed while it was read).
    pub(crate) fn note(&mut self, item: &Item, note: String) {
        self.skipped.push((item.path.clone(), note));
    }
}

/// Seconds since the Unix epoch (0 for earlier or unknown times).
pub(crate) fn unix_secs(time: Option<SystemTime>) -> u64 {
    time.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// Windows attribute bits worth keeping in an archive.
#[cfg(windows)]
pub(crate) const WIN_ATTRIBUTE_MASK: u32 = 0x1 /* READONLY */ | 0x2 /* HIDDEN */ | 0x4 /* SYSTEM */
    | 0x10 /* DIRECTORY */ | 0x20 /* ARCHIVE */;
