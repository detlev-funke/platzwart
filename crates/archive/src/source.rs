//! Reading source files and handling the temporary output file.

use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use crate::walk::Item;
use crate::{ArchiveError, Progress};

/// Read buffer per source file; also the granularity of cancellation checks while copying.
pub(crate) const CHUNK: usize = 256 * 1024;
/// Write buffer in front of the archive file.
pub(crate) const OUT_BUF: usize = 256 * 1024;

/// The archive being written, as `<output>.part` next to the final file. Deleted on drop unless
/// [`PartFile::finish`] renamed it to the final name.
pub(crate) struct PartFile {
    path: PathBuf,
    armed: bool,
}

impl PartFile {
    pub(crate) fn create(output: &Path) -> Result<(PartFile, File), ArchiveError> {
        let Some(file_name) = output.file_name() else {
            return Err(ArchiveError::Io(
                output.to_owned(),
                io::Error::new(io::ErrorKind::InvalidInput, "Kein Dateiname angegeben"),
            ));
        };
        let dir = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut last_err = None;
        for i in 0..100u32 {
            let mut name = file_name.to_os_string();
            if i > 0 {
                name.push(format!(".{i}"));
            }
            name.push(".part");
            let path = dir.join(name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((PartFile { path, armed: true }, file)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => last_err = Some(err),
                Err(err) => return Err(ArchiveError::Io(path, err)),
            }
        }
        Err(ArchiveError::Io(
            output.to_owned(),
            last_err.unwrap_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists)),
        ))
    }

    /// Flushes `file` to disk, closes it and renames it to `output`. Returns the archive size.
    pub(crate) fn finish(mut self, file: File, output: &Path) -> Result<u64, ArchiveError> {
        let io_err = |err| ArchiveError::Io(self.path.clone(), err);
        file.sync_all().map_err(io_err)?;
        let len = file.metadata().map_err(io_err)?.len();
        drop(file);
        fs::rename(&self.path, output).map_err(|err| ArchiveError::Io(output.to_owned(), err))?;
        self.armed = false;
        Ok(len)
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// An opened source file whose first chunk was already read.
pub(crate) struct Source {
    pub reader: BufReader<File>,
    /// Size when it was opened.
    pub len: u64,
}

impl Source {
    /// Opens the file and reads its first chunk, so that permission errors, sharing violations
    /// and byte-range locks surface before anything about the file is written to the archive.
    pub(crate) fn open(path: &Path) -> io::Result<Source> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("Keine reguläre Datei mehr"));
        }
        let mut reader = BufReader::with_capacity(CHUNK, file);
        loop {
            match reader.fill_buf() {
                Ok(_) => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
        Ok(Source {
            reader,
            len: meta.len(),
        })
    }

    /// True when the file turned out to be empty.
    pub(crate) fn is_empty(&self) -> bool {
        self.reader.buffer().is_empty()
    }
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reader.read(buf)
    }
}

pub(crate) enum CopyError {
    Read(io::Error),
    Write(io::Error),
    Cancelled,
}

/// Copies at most `limit` bytes from `src` to `dst`, counting them in `copied` and `progress`.
pub(crate) fn copy(
    src: &mut BufReader<File>,
    dst: &mut impl Write,
    limit: u64,
    copied: &mut u64,
    progress: &Progress,
) -> Result<(), CopyError> {
    while *copied < limit {
        if progress.is_cancelled() {
            return Err(CopyError::Cancelled);
        }
        let buf = match src.fill_buf() {
            Ok(buf) => buf,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(CopyError::Read(err)),
        };
        if buf.is_empty() {
            break;
        }
        let n = buf
            .len()
            .min(usize::try_from(limit - *copied).unwrap_or(usize::MAX));
        dst.write_all(&buf[..n]).map_err(CopyError::Write)?;
        src.consume(n);
        *copied += n as u64;
        progress.add_bytes(n as u64);
    }
    Ok(())
}

/// The first error a [`Tracked`] reader got from its source, to tell read errors apart from
/// write errors after an archive library failed.
pub(crate) type ReadFailure = RefCell<Option<(PathBuf, io::Error)>>;

/// Wraps the content of one file for an archive library that does the reading itself: counts
/// progress, aborts on cancellation and remembers read errors.
pub(crate) struct Tracked<'a, R> {
    inner: R,
    item: &'a Item,
    progress: &'a Progress,
    failure: &'a ReadFailure,
    read: u64,
    started: bool,
    finished: bool,
}

impl<'a, R: Read> Tracked<'a, R> {
    pub(crate) fn new(
        inner: R,
        item: &'a Item,
        progress: &'a Progress,
        failure: &'a ReadFailure,
    ) -> Self {
        Self {
            inner,
            item,
            progress,
            failure,
            read: 0,
            started: false,
            finished: false,
        }
    }
}

impl<R: Read> Read for Tracked<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.progress.is_cancelled() {
            return Err(io::Error::other("Archivierung abgebrochen"));
        }
        if !self.started {
            self.started = true;
            self.progress.set_current(self.item.name.clone());
        }
        match self.inner.read(buf) {
            Ok(0) => {
                if !self.finished && !buf.is_empty() {
                    self.finished = true;
                    self.progress.finish_file(self.item.size, self.read);
                }
                Ok(0)
            }
            Ok(n) => {
                self.read += n as u64;
                self.progress.add_bytes(n as u64);
                Ok(n)
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => Err(err),
            Err(err) => {
                let copy = io::Error::new(err.kind(), err.to_string());
                self.failure
                    .borrow_mut()
                    .get_or_insert_with(|| (self.item.path.clone(), err));
                Err(copy)
            }
        }
    }
}
