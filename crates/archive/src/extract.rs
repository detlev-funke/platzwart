//! Extracting archives (ZIP, 7z, tar, tar.gz, tar.zst) into a folder – also
//! the many formats that are ZIP inside: Office (docx, xlsx, pptx),
//! OpenDocument, EPUB, Java and Android packages, NuGet, VSIX, wheels, MSIX.
//!
//! Safe by construction: entry paths that would leave the target folder
//! (absolute paths, `..`, drive letters) are skipped, links are not created,
//! and existing files are not overwritten (they are reported as skipped) –
//! unless [`extract_choosing`] is told to replace them, or to put the new
//! one beside them under a free name; [`conflicts`] tells beforehand which
//! files are in the way. A replacement is written whole beside the file
//! first, then put in its place. Cancelling, or an error, only stops:
//! nothing after it is extracted, and what is written whole stays. The one
//! file it broke off in – made just then by this call – is removed, so no
//! cut-off file stays under a real name. Nothing else is ever deleted but
//! what was chosen to be replaced.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::password::{Lock, Method, Password, sevenz_error};
use crate::{ArchiveError, Phase, Progress};

/// The kinds of archive [`extract`] reads, by file name.
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarZst,
}

/// Endings and what is inside; the longer ones first (`.tar.gz` before `.gz`).
const ENDINGS: &[(&str, Kind)] = &[
    (".tar.gz", Kind::TarGz),
    (".tgz", Kind::TarGz),
    (".tar.zst", Kind::TarZst),
    (".tzst", Kind::TarZst),
    (".tar", Kind::Tar),
    (".7z", Kind::SevenZ),
    (".zip", Kind::Zip),
    // ZIP containers: Office Open XML, OpenDocument, e-books, packages.
    (".docx", Kind::Zip),
    (".docm", Kind::Zip),
    (".dotx", Kind::Zip),
    (".xlsx", Kind::Zip),
    (".xlsm", Kind::Zip),
    (".xltx", Kind::Zip),
    (".pptx", Kind::Zip),
    (".pptm", Kind::Zip),
    (".potx", Kind::Zip),
    (".vsdx", Kind::Zip),
    (".odt", Kind::Zip),
    (".ods", Kind::Zip),
    (".odp", Kind::Zip),
    (".odg", Kind::Zip),
    (".epub", Kind::Zip),
    (".jar", Kind::Zip),
    (".war", Kind::Zip),
    (".ear", Kind::Zip),
    (".apk", Kind::Zip),
    (".aab", Kind::Zip),
    (".aar", Kind::Zip),
    (".nupkg", Kind::Zip),
    (".vsix", Kind::Zip),
    (".whl", Kind::Zip),
    (".xpi", Kind::Zip),
    (".msix", Kind::Zip),
    (".appx", Kind::Zip),
    (".kmz", Kind::Zip),
    (".3mf", Kind::Zip),
    (".sketch", Kind::Zip),
];

impl Kind {
    /// The kind of `path` by its name, or `None` if it cannot be extracted.
    pub fn of(path: &Path) -> Option<Kind> {
        ending(path).map(|(_, kind)| kind)
    }

    /// The folder name to extract into: `name.tar.gz` → `name`, but
    /// `Bericht.docx` → `Bericht (docx)`, so the folder does not look like
    /// the document itself.
    pub fn stem(path: &Path) -> String {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match ending(path) {
            Some((ext, _)) if is_plain_archive(ext) => name[..name.len() - ext.len()].to_string(),
            Some((ext, _)) => format!("{} ({})", &name[..name.len() - ext.len()], &name[name.len() - ext.len() + 1..]),
            None => name,
        }
    }
}

fn ending(path: &Path) -> Option<(&'static str, Kind)> {
    let name = path.file_name()?.to_string_lossy();
    ENDINGS.iter().copied().find(|(ext, _)| has_ending(&name, ext))
}

/// `name` ends in `ext` (ASCII, in any case) with more before it. Compared
/// as it stands: lowercased, the Kelvin sign (U+212A) became a `k` of another
/// length, and the name was cut inside a character.
fn has_ending(name: &str, ext: &str) -> bool {
    name.len() > ext.len() && name.get(name.len() - ext.len()..).is_some_and(|end| end.eq_ignore_ascii_case(ext))
}

/// Archives as such (not documents or packages that are ZIP inside).
fn is_plain_archive(ext: &str) -> bool {
    matches!(ext, ".tar.gz" | ".tgz" | ".tar.zst" | ".tzst" | ".tar" | ".7z" | ".zip")
}

/// Result of a successful [`extract`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extracted {
    /// Files written (folders not counted).
    pub files: u64,
    /// Their size.
    pub bytes: u64,
    /// What this call created (for undo): the target folder if it was new,
    /// else each topmost new folder and each new file in a folder that was
    /// there before – never something that existed already.
    pub created: Vec<PathBuf>,
    /// Entries left out, with the reason (exists already, unsafe path, link).
    pub skipped: Vec<(PathBuf, String)>,
    /// Files that were there and were replaced, as chosen (see
    /// [`extract_choosing`]) – not in `created`: undo cannot bring back
    /// what they held.
    pub replaced: Vec<PathBuf>,
}

/// An [`extract`] that stopped – cancelled ([`ArchiveError::Cancelled`]) or
/// failed – with what it had written whole until then, which stays.
#[derive(Debug)]
pub struct Stopped {
    /// Why it stopped.
    pub error: ArchiveError,
    /// What stays, as far as it got (for undo, like [`Extracted::created`]).
    pub done: Extracted,
}

/// What [`extract_choosing`] does with a file of the archive whose place is
/// taken by a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OnConflict {
    /// Leaves what is there; the entry is skipped (as [`extract`] does).
    Skip,
    /// Puts the entry in its place – written whole beside it first. What
    /// was there is gone (see [`Extracted::replaced`]).
    Replace,
    /// Puts the entry beside it under a free name with a number
    /// (`Bericht (2).txt`).
    KeepBoth,
}

/// A file of an archive whose place is taken already (see [`conflicts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// Its path inside the archive, as written there.
    pub entry: String,
    /// Where it goes.
    pub target: PathBuf,
    /// Its unpacked size.
    pub size: u64,
    /// When it was changed last, as the archive says (if it says).
    pub modified: Option<SystemTime>,
    /// The size of what is there …
    pub existing_size: u64,
    /// … and when that was changed last.
    pub existing_modified: Option<SystemTime>,
    /// A folder is there: it stays, whatever is chosen.
    pub existing_is_dir: bool,
}

/// The files of `archive` that, extracted into `dest`, would go where
/// something is already – each place once, in the archive's order. A
/// folder of the archive that is there already is none (what is in it is
/// merged); what [`extract`] leaves out anyway (unsafe paths, links) is
/// left out. Reads the table of contents (a tar archive: all of it); a 7z
/// archive with its names encrypted needs the `password`.
///
/// Blocking; run it on a background thread.
pub fn conflicts(archive: &Path, dest: &Path, password: Option<&Password>) -> Result<Vec<Conflict>, ArchiveError> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    walk(archive, password, &mut |entry| {
        if entry.is_dir || entry.is_link {
            return true;
        }
        let Some(relative) = safe_relative(&entry.path) else { return true };
        let target = dest.join(relative);
        if let Ok(there) = fs::metadata(&target)
            && seen.insert(target.clone())
        {
            found.push(Conflict {
                entry: entry.path,
                target,
                size: entry.size,
                modified: entry.modified,
                existing_size: if there.is_dir() { 0 } else { there.len() },
                existing_modified: there.modified().ok(),
                existing_is_dir: there.is_dir(),
            });
        }
        true
    })?;
    Ok(found)
}

/// Extracts `archive` into the folder `dest` (created if missing); files
/// there already stay (see [`extract_choosing`]).
///
/// Blocking; run it on a background thread and watch `progress`: its bytes
/// are those read from the archive file, against the archive's size.
pub fn extract(archive: &Path, dest: &Path, progress: &Progress) -> Result<Extracted, Box<Stopped>> {
    extract_choosing(archive, dest, progress, None, &|_| OnConflict::Skip)
}

/// As [`extract`], asking `choose` – with the path a file of the archive
/// goes to – what to do where a file is there already. A folder in the
/// way stays, whatever is chosen (the entry is skipped).
///
/// A locked archive (see [`crate::lock`]) needs its `password`: without
/// one it stops with [`ArchiveError::PasswordNeeded`], with a wrong one
/// with [`ArchiveError::WrongPassword`] – at the first file encrypted (a
/// 7z archive with its names encrypted: before anything). Prove the
/// password with [`crate::check_password`] first: a wrong one may get past
/// a file's check value, and then only its checksum tells.
pub fn extract_choosing(
    archive: &Path,
    dest: &Path,
    progress: &Progress,
    password: Option<&Password>,
    choose: &dyn Fn(&Path) -> OnConflict,
) -> Result<Extracted, Box<Stopped>> {
    let stopped = |error: ArchiveError| Box::new(Stopped { error, done: Extracted::default() });
    let (kind, file) = open_archive(archive, progress).map_err(stopped)?;
    let dest_existed = dest.exists();
    fs::create_dir_all(dest).map_err(|e| stopped(ArchiveError::Io(dest.to_path_buf(), e)))?;

    let mut out = Output { dest: dest.to_path_buf(), progress, done: Extracted::default(), new_dirs: HashSet::new(), choose };
    let result = read_entries(archive, kind, file, progress, password, &mut out);
    progress.set_current(String::new());
    let mut done = out.done;
    // A new target folder holds only what this call made: it stands for it.
    if !dest_existed {
        done.created = vec![dest.to_path_buf()];
    }
    match result {
        Ok(()) => {
            progress.set_phase(Phase::Finished);
            Ok(done)
        }
        // Cancelled or failed: what is written whole stays, as it is.
        Err(error) => Err(Box::new(Stopped { error, done })),
    }
}

/// Opens the archive file to read. A virus scanner may hold a file just
/// written for a moment (Windows: a sharing violation): then it is tried
/// again, for up to a second.
pub(crate) fn open_file(path: &Path) -> io::Result<File> {
    let mut tries = 0;
    loop {
        match File::open(path) {
            Err(err) if cfg!(windows) && tries < 20 && matches!(err.raw_os_error(), Some(32 | 33)) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            opened => return opened,
        }
    }
}

/// Opens `archive`, counting its size into `progress` (the bytes read
/// from it are what goes on): its kind and the file.
fn open_archive(archive: &Path, progress: &Progress) -> Result<(Kind, File), ArchiveError> {
    let kind = Kind::of(archive).ok_or_else(|| ArchiveError::Archive(format!("\"{}\" is no known archive", archive.display())))?;
    let io_err = |err: io::Error| ArchiveError::Io(archive.to_path_buf(), err);
    let file = open_file(archive).map_err(io_err)?;
    let size = file.metadata().map_err(io_err)?.len();
    progress.add_total(0, size);
    progress.set_phase(Phase::Writing);
    Ok((kind, file))
}

/// Hands each entry of `file` (the archive at `archive`, of `kind`) to
/// `out`, counting what is read of the file into `progress`.
fn read_entries(
    archive: &Path,
    kind: Kind,
    file: File,
    progress: &Progress,
    password: Option<&Password>,
    out: &mut dyn Entries,
) -> Result<(), ArchiveError> {
    let source = Counting { inner: file, progress };
    match kind {
        Kind::Zip => read_zip(source, out, password),
        Kind::SevenZ => read_7z(source, out, password),
        Kind::Tar => read_tar(source, out),
        Kind::TarGz => read_tar(flate2::read::MultiGzDecoder::new(source), out),
        Kind::TarZst => match zstd::stream::read::Decoder::new(source) {
            Ok(decoder) => read_tar(decoder, out),
            Err(err) => Err(ArchiveError::Io(archive.to_path_buf(), err)),
        },
    }
}

/// What reading an archive hands its entries to: [`Output`] writes them,
/// [`Tester`] only reads them through.
trait Entries {
    fn progress(&self) -> &Progress;
    fn dir(&mut self, name: &str) -> Result<(), ArchiveError>;
    fn file(&mut self, name: &str, reader: &mut dyn Read, modified: Option<SystemTime>) -> Result<(), ArchiveError>;
    fn link(&mut self, name: &str);
}

/// What [`test`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tested {
    /// Files read through whole, their checksums right.
    pub files: u64,
    /// Their unpacked size.
    pub bytes: u64,
    /// Entries that are broken – their checksum wrong, their data not to
    /// be unpacked –, with what the reader said. An entry of `""`: the
    /// archive itself (from there on it could not be read).
    pub broken: Vec<(String, String)>,
}

impl Tested {
    /// Nothing broken.
    pub fn ok(&self) -> bool {
        self.broken.is_empty()
    }
}

/// Reads every file of `archive` through as extracting would – checking
/// its checksum (ZIP, 7z, the gzip and Zstandard frames) – and writes
/// nothing. A broken file of a ZIP archive is noted and the next one read;
/// in the other formats what follows depends on it, so the test ends
/// there (noted too).
///
/// A locked archive needs its `password` (as [`extract_choosing`]).
/// Cancelling ([`Progress::cancel`]) stops it with
/// [`ArchiveError::Cancelled`]; it pauses like extracting.
///
/// Blocking; run it on a background thread and watch `progress`: its bytes
/// are those read from the archive file, against the archive's size.
pub fn test(archive: &Path, progress: &Progress, password: Option<&Password>) -> Result<Tested, ArchiveError> {
    let (kind, file) = open_archive(archive, progress)?;
    let mut tester = Tester { progress, done: Tested::default(), buffer: vec![0; 256 * 1024] };
    let result = read_entries(archive, kind, file, progress, password, &mut tester);
    progress.set_current(String::new());
    let mut done = tester.done;
    match result {
        Ok(()) => {}
        Err(err @ (ArchiveError::Cancelled | ArchiveError::PasswordNeeded | ArchiveError::WrongPassword)) => return Err(err),
        // What the broken file it stopped at said was noted already.
        Err(_) if !done.broken.is_empty() && !matches!(kind, Kind::Zip) => {}
        Err(err) => done.broken.push((String::new(), err.to_string())),
    }
    progress.set_phase(Phase::Finished);
    Ok(done)
}

/// Reads each file through into nothing, counting what is whole.
struct Tester<'a> {
    progress: &'a Progress,
    done: Tested,
    buffer: Vec<u8>,
}

impl Entries for Tester<'_> {
    fn progress(&self) -> &Progress {
        self.progress
    }

    fn dir(&mut self, _: &str) -> Result<(), ArchiveError> {
        Ok(())
    }

    fn file(&mut self, name: &str, reader: &mut dyn Read, _: Option<SystemTime>) -> Result<(), ArchiveError> {
        self.progress.set_current(name.to_string());
        let mut read = 0u64;
        loop {
            self.progress.check_cancel()?;
            match reader.read(&mut self.buffer) {
                Ok(0) => break,
                Ok(n) => read += n as u64,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => {
                    self.done.broken.push((name.to_string(), err.to_string()));
                    return Ok(());
                }
            }
        }
        self.done.files += 1;
        self.done.bytes += read;
        Ok(())
    }

    fn link(&mut self, _: &str) {}
}

/// Counts what is read from the archive file into the progress.
struct Counting<'a> {
    inner: File,
    progress: &'a Progress,
}

impl Read for Counting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.progress.add_bytes(n as u64);
        Ok(n)
    }
}

impl Seek for Counting<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Writes the entries below `dest`.
struct Output<'a> {
    dest: PathBuf,
    progress: &'a Progress,
    done: Extracted,
    /// The folders among `done.created`, to find what lies inside one.
    new_dirs: HashSet<PathBuf>,
    /// What to do where a file is in the way.
    choose: &'a dyn Fn(&Path) -> OnConflict,
}

impl Output<'_> {
    /// Where an entry named `name` goes, or `None` (skipped) if the name
    /// would leave the target folder.
    fn target(&mut self, name: &str) -> Option<PathBuf> {
        match safe_relative(name) {
            Some(relative) => Some(self.dest.join(relative)),
            None => {
                if !name.trim_matches(['/', '\\', '.']).is_empty() {
                    self.done.skipped.push((PathBuf::from(name), "unsafe path".into()));
                }
                None
            }
        }
    }

    /// Remembers `path`, which this call has just made, unless it lies in a
    /// folder this call made (that one stands for it).
    fn note_created(&mut self, path: &Path, is_dir: bool) {
        let in_new_dir = path
            .ancestors()
            .skip(1)
            .take_while(|dir| *dir != self.dest)
            .any(|dir| self.new_dirs.contains(dir));
        if in_new_dir {
            return;
        }
        if is_dir {
            self.new_dirs.insert(path.to_path_buf());
        }
        self.done.created.push(path.to_path_buf());
    }

    fn dir(&mut self, name: &str) -> Result<(), ArchiveError> {
        let Some(path) = self.target(name) else { return Ok(()) };
        self.make_parents(&path, true)
    }

    /// Creates the missing folders up to `path` (including it if `itself`).
    fn make_parents(&mut self, path: &Path, itself: bool) -> Result<(), ArchiveError> {
        let dir = if itself { Some(path) } else { path.parent() };
        let Some(dir) = dir else { return Ok(()) };
        if dir.is_dir() {
            return Ok(());
        }
        // The topmost missing folder is what this call creates.
        let mut top = dir;
        while let Some(parent) = top.parent() {
            if parent.exists() || parent == self.dest {
                break;
            }
            top = parent;
        }
        let created_top = !top.exists();
        fs::create_dir_all(dir).map_err(|e| ArchiveError::Io(dir.to_path_buf(), e))?;
        if created_top {
            self.note_created(top, true);
        }
        Ok(())
    }

    fn file(&mut self, name: &str, reader: &mut dyn Read, modified: Option<SystemTime>) -> Result<(), ArchiveError> {
        self.progress.check_cancel()?;
        let Some(path) = self.target(name) else { return Ok(()) };
        let (mut replace, mut keep_both) = (false, false);
        if path.exists() {
            // A folder in the way stays, whatever was chosen.
            let choice = if path.is_dir() { OnConflict::Skip } else { (self.choose)(&path) };
            match choice {
                OnConflict::Skip => {
                    self.done.skipped.push((path, "exists already".into()));
                    return Ok(());
                }
                OnConflict::Replace => replace = true,
                OnConflict::KeepBoth => keep_both = true,
            }
        }
        self.make_parents(&path, false)?;
        self.progress.set_current(name.to_string());
        // Replacing: written whole beside it first, then put in its place –
        // until then what is there stays as it was.
        let (at, mut file) = if replace {
            part_beside(&path).map_err(|e| ArchiveError::Io(path.clone(), e))?
        } else {
            match claim(&path, keep_both).map_err(|e| ArchiveError::Io(path.clone(), e))? {
                Some((at, file)) => {
                    self.note_created(&at, false);
                    (at, file)
                }
                None => {
                    self.done.skipped.push((path, "exists already".into()));
                    return Ok(());
                }
            }
        };
        let written = match write_entry(&mut file, reader, name, &at, self.progress) {
            Ok(written) => written,
            Err(err) => {
                // Cut off (cancelled, or the archive or the disk failed): this
                // one file, made just now by `create_new`, goes again – the
                // only thing extracting ever removes but what it replaces.
                drop(file);
                let _ = fs::remove_file(&at);
                self.done.created.retain(|p| p != &at);
                return Err(err);
            }
        };
        if let Some(modified) = modified {
            let _ = file.set_modified(modified);
        }
        if replace {
            drop(file);
            if let Err(err) = fs::rename(&at, &path) {
                // Not to be replaced (read-only, in use): it stays as it was.
                let _ = fs::remove_file(&at);
                self.done.skipped.push((path, format!("not replaced: {err}")));
                return Ok(());
            }
            self.done.replaced.push(path);
        }
        self.done.files += 1;
        self.done.bytes += written;
        Ok(())
    }

    fn link(&mut self, name: &str) {
        self.done.skipped.push((PathBuf::from(name), "link".into()));
    }
}

impl Entries for Output<'_> {
    fn progress(&self) -> &Progress {
        self.progress
    }

    fn dir(&mut self, name: &str) -> Result<(), ArchiveError> {
        Output::dir(self, name)
    }

    fn file(&mut self, name: &str, reader: &mut dyn Read, modified: Option<SystemTime>) -> Result<(), ArchiveError> {
        Output::file(self, name, reader, modified)
    }

    fn link(&mut self, name: &str) {
        Output::link(self, name);
    }
}

/// The first free `name (2).ext`, `name (3).ext` … beside `path` (a name
/// without a dot, or starting with one, gets the number at its end).
fn free_beside(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name, String::new()),
    };
    (2..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|candidate| fs::symlink_metadata(candidate).is_err())
        .expect("some number is free")
}

/// A new file at `path` – or (`keep_both`) at the first free name beside
/// it –, made with `create_new`: nothing there is ever written over. None:
/// `path` was taken meanwhile – by another archive extracted into the same
/// folder at the same time, say; to keep both, the next free name is
/// taken instead.
fn claim(path: &Path, keep_both: bool) -> io::Result<Option<(PathBuf, File)>> {
    let mut at = if keep_both { free_beside(path) } else { path.to_path_buf() };
    for _ in 0..1000 {
        match File::create_new(&at) {
            Ok(file) => return Ok(Some((at, file))),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && keep_both => at = free_beside(path),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
            Err(err) => return Err(err),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// A new file beside `path`, to write what replaces it into.
fn part_beside(path: &Path) -> io::Result<(PathBuf, File)> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut n = 0u32;
    loop {
        let part = path.with_file_name(format!(".{name}.{n}.part"));
        match File::create_new(&part) {
            Ok(file) => return Ok((part, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(err) => return Err(err),
        }
    }
}

/// Copies the entry `name` from `reader` into `file` (at `path`), checking
/// for a cancel between chunks. The bytes written.
fn write_entry(file: &mut File, reader: &mut dyn Read, name: &str, path: &Path, progress: &Progress) -> Result<u64, ArchiveError> {
    let mut buffer = vec![0u8; 256 * 1024];
    let mut written = 0u64;
    loop {
        progress.check_cancel()?;
        let n = match reader.read(&mut buffer) {
            Ok(0) => return Ok(written),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(ArchiveError::Archive(format!("{name}: {err}"))),
        };
        file.write_all(&buffer[..n]).map_err(|e| ArchiveError::Io(path.to_path_buf(), e))?;
        written += n as u64;
    }
}

/// `name` as a path below the target folder, any of `/` and `\` as
/// separator, each part made a local name ([`platzwart_names::local_name`]:
/// `a:b` → `a_b`, `CON` → `_CON`); `None` for absolute paths, `..`, a drive
/// (`C:…`) at the start or an empty name.
fn safe_relative(name: &str) -> Option<PathBuf> {
    if name.starts_with(['/', '\\']) {
        return None;
    }
    let mut path = PathBuf::new();
    for (ix, part) in name.split(['/', '\\']).enumerate() {
        match part {
            "" | "." => continue,
            ".." => return None,
            part if ix == 0 && is_drive(part) => return None,
            part => path.push(platzwart_names::local_name(part)?),
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

/// `C:` or `c:x` – a part that names a drive on Windows.
fn is_drive(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// An entry of an archive, as listed without extracting it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// Its path inside the archive, with `/`.
    pub path: String,
    /// Unpacked size (0 for folders).
    pub size: u64,
    /// A folder, not a file.
    pub is_dir: bool,
    /// Its data is encrypted: it needs the password.
    pub encrypted: bool,
}

/// What [`list`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    /// What was listed, up to the limit.
    pub entries: Vec<ArchiveEntry>,
    /// There are more entries than the limit.
    pub truncated: bool,
    /// How the archive is locked (as far as listed), if it is.
    pub lock: Option<Lock>,
}

/// The entries of `archive` (up to `limit`), without extracting anything:
/// ZIP and 7z from their table of contents; tar is read through. A 7z
/// archive with its names encrypted needs the `password`: without one it
/// is [`ArchiveError::PasswordNeeded`], with a wrong one
/// [`ArchiveError::WrongPassword`].
pub fn list(archive: &Path, limit: usize, password: Option<&Password>) -> Result<Contents, ArchiveError> {
    let mut contents = Contents::default();
    contents.lock = walk(archive, password, &mut |entry| {
        if contents.entries.len() >= limit {
            contents.truncated = true;
            return false;
        }
        contents.entries.push(ArchiveEntry { path: entry.path, size: entry.size, is_dir: entry.is_dir, encrypted: entry.encrypted });
        true
    })?;
    Ok(contents)
}

/// An entry as the table of contents gives it.
struct Listed {
    /// With `/`, as written in the archive.
    path: String,
    /// Unpacked size (0 for folders).
    size: u64,
    is_dir: bool,
    is_link: bool,
    modified: Option<SystemTime>,
    encrypted: bool,
}

/// Hands each entry of `archive` to `visit`, in order, until it says
/// `false` – without extracting anything: ZIP and 7z from their table of
/// contents; tar is read through (only its folders and files). How the
/// archive is locked, as far as it was visited.
fn walk(archive: &Path, password: Option<&Password>, visit: &mut dyn FnMut(Listed) -> bool) -> Result<Option<Lock>, ArchiveError> {
    let kind = Kind::of(archive).ok_or_else(|| ArchiveError::Archive(format!("\"{}\" is no known archive", archive.display())))?;
    let open = || open_file(archive).map_err(|e| ArchiveError::Io(archive.to_path_buf(), e));
    let failed = |e: &dyn std::fmt::Display| ArchiveError::Archive(e.to_string());
    let mut lock = None;
    match kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(io::BufReader::new(open()?)).map_err(|e| failed(&e))?;
            for ix in 0..zip.len() {
                let entry = zip.by_index_raw(ix).map_err(|e| failed(&e))?;
                let path = entry.name().map_err(|e| failed(&e))?.into_owned();
                let is_dir = entry.is_dir();
                let encrypted = entry.encrypted();
                if encrypted && lock.is_none() {
                    lock = Some(Lock { method: crate::password::zip_method(entry.extra_data().as_deref()), names: false });
                }
                let listed = Listed {
                    size: if is_dir { 0 } else { entry.size() },
                    is_dir,
                    is_link: entry.is_symlink(),
                    modified: zip_time(entry.last_modified()),
                    path,
                    encrypted,
                };
                if !visit(listed) {
                    break;
                }
            }
        }
        Kind::SevenZ => {
            let (read, names) = open_7z(&mut io::BufReader::new(open()?), password)?;
            for (ix, entry) in read.files.iter().enumerate() {
                let is_dir = entry.is_directory();
                let encrypted = read.is_file_encrypted(ix);
                if encrypted || names {
                    lock = Some(Lock { method: Method::Aes(256), names });
                }
                let modified = entry.has_last_modified_date.then(|| nt_time(entry.last_modified_date.into())).flatten();
                let listed = Listed { path: entry.name().to_string(), size: if is_dir { 0 } else { entry.size() }, is_dir, is_link: false, modified, encrypted };
                if !visit(listed) {
                    break;
                }
            }
        }
        Kind::Tar | Kind::TarGz | Kind::TarZst => {
            let file = io::BufReader::new(open()?);
            let source: Box<dyn Read> = match kind {
                Kind::TarGz => Box::new(flate2::read::MultiGzDecoder::new(file)),
                Kind::TarZst => Box::new(zstd::stream::read::Decoder::new(file).map_err(|e| failed(&e))?),
                _ => Box::new(file),
            };
            let mut tar = tar::Archive::new(source);
            for entry in tar.entries().map_err(|e| failed(&e))? {
                let entry = entry.map_err(|e| failed(&e))?;
                let kind = entry.header().entry_type();
                if !(kind.is_dir() || kind.is_file() || kind.is_contiguous()) {
                    continue;
                }
                let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
                let modified = entry.header().mtime().ok().and_then(tar_time);
                let listed =
                    Listed { path, size: if kind.is_dir() { 0 } else { entry.size() }, is_dir: kind.is_dir(), is_link: false, modified, encrypted: false };
                if !visit(listed) {
                    break;
                }
            }
        }
    }
    Ok(lock)
}

/// A ZIP entry's time (DOS time, local time), if it has a valid one.
fn zip_time(time: Option<zip::DateTime>) -> Option<SystemTime> {
    time.and_then(|t| chrono::NaiveDateTime::try_from(t).ok())
        .and_then(|t| t.and_local_timezone(chrono::Local).earliest())
        .map(SystemTime::from)
}

/// A tar entry's time (seconds since 1970), if the system can hold it.
fn tar_time(seconds: u64) -> Option<SystemTime> {
    SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(seconds))
}

/// The table of contents of the 7z archive `source` – where the names are
/// encrypted, read with `password` –, and whether they are.
fn open_7z<R: Read + Seek>(source: &mut R, password: Option<&Password>) -> Result<(sevenz_rust2::Archive, bool), ArchiveError> {
    match sevenz_rust2::Archive::read(source, &sevenz_rust2::Password::empty()) {
        Ok(read) => Ok((read, false)),
        Err(sevenz_rust2::Error::PasswordRequired) => {
            let password = password.ok_or(ArchiveError::PasswordNeeded)?;
            // Decrypted with a wrong key, the header's checksum fails.
            let read = sevenz_rust2::Archive::read(source, &password.sevenz()).map_err(|_| ArchiveError::WrongPassword)?;
            Ok((read, true))
        }
        Err(err) => Err(sevenz_error(err)),
    }
}

/// A ZIP reader's error: a password wrong or missing as such.
fn zip_error(err: zip::result::ZipError) -> ArchiveError {
    match err {
        zip::result::ZipError::InvalidPassword => ArchiveError::WrongPassword,
        zip::result::ZipError::UnsupportedArchive(zip::result::ZipError::PASSWORD_REQUIRED) => ArchiveError::PasswordNeeded,
        other => ArchiveError::Archive(other.to_string()),
    }
}

/// A file of a locked archive that could not be read before any other of
/// them was – with a `password` given: that password is wrong (a wrong one
/// may get past ZipCrypto's check value; the checksum then fails). Else
/// what it is.
fn first_failure(err: ArchiveError, encrypted: bool, proven: bool, password: Option<&Password>) -> ArchiveError {
    match err {
        ArchiveError::Archive(_) if encrypted && !proven && password.is_some() => ArchiveError::WrongPassword,
        other => other,
    }
}

fn read_zip<R: Read + Seek>(source: R, out: &mut dyn Entries, password: Option<&Password>) -> Result<(), ArchiveError> {
    let mut zip = zip::ZipArchive::new(source).map_err(zip_error)?;
    // A file encrypted was read whole: the password is right.
    let mut proven = false;
    for ix in 0..zip.len() {
        out.progress().check_cancel()?;
        let encrypted = zip.by_index_raw(ix).map_err(zip_error)?.encrypted();
        let entry = match (encrypted, password) {
            (false, _) => zip.by_index(ix),
            (true, None) => return Err(ArchiveError::PasswordNeeded),
            (true, Some(password)) => zip.by_index_decrypt(ix, password.as_str().as_bytes()),
        };
        let mut entry = entry.map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?.into_owned();
        if entry.is_dir() {
            out.dir(&name)?;
        } else if entry.is_symlink() {
            out.link(&name);
        } else {
            let modified = zip_time(entry.last_modified());
            out.file(&name, &mut entry, modified).map_err(|err| first_failure(err, encrypted, proven, password))?;
            proven |= encrypted;
        }
    }
    Ok(())
}

fn read_7z<R: Read + Seek>(mut source: R, out: &mut dyn Entries, password: Option<&Password>) -> Result<(), ArchiveError> {
    let (read, _) = open_7z(&mut source, password)?;
    // An archive is encrypted as a whole (each block on its own, strictly).
    let locked = (0..read.files.len()).any(|ix| read.is_file_encrypted(ix));
    let key = password.map(Password::sevenz).unwrap_or_else(sevenz_rust2::Password::empty);
    let mut reader = sevenz_rust2::ArchiveReader::from_archive(read, source, key);
    let mut failure = None;
    let mut proven = false;
    let result = reader.for_each_entries(|entry, data| {
        let step = if entry.is_directory() {
            out.dir(entry.name())
        } else {
            let modified = entry.has_last_modified_date.then(|| nt_time(entry.last_modified_date.into())).flatten();
            out.file(entry.name(), data, modified)
        };
        match step {
            Ok(()) => {
                proven |= locked && entry.has_stream;
                Ok(true)
            }
            Err(err) => {
                failure = Some(first_failure(err, locked && entry.has_stream, proven, password));
                Ok(false)
            }
        }
    });
    if let Some(err) = failure {
        return Err(err);
    }
    result.map(|_| ()).map_err(|err| match err {
        // The data of a block decrypted with a wrong key does not unpack.
        sevenz_rust2::Error::MaybeBadPassword(_) if locked && !proven && password.is_some() => ArchiveError::WrongPassword,
        other => sevenz_error(other),
    })
}

/// A Windows file time (100 ns since 1601), if the system can hold it – an
/// archive may say anything (sevenz's own conversion panics then).
fn nt_time(ticks: u64) -> Option<SystemTime> {
    const TO_1970: std::time::Duration = std::time::Duration::from_secs(11_644_473_600);
    let since_1601 = std::time::Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    SystemTime::UNIX_EPOCH.checked_sub(TO_1970)?.checked_add(since_1601)
}

fn read_tar<R: Read>(source: R, out: &mut dyn Entries) -> Result<(), ArchiveError> {
    let mut tar = tar::Archive::new(source);
    let entries = tar.entries().map_err(|e| ArchiveError::Archive(e.to_string()))?;
    for entry in entries {
        out.progress().check_cancel()?;
        let mut entry = entry.map_err(|e| ArchiveError::Archive(e.to_string()))?;
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            out.dir(&name)?;
        } else if kind.is_file() || kind.is_contiguous() {
            let modified = entry.header().mtime().ok().and_then(tar_time);
            out.file(&name, &mut entry, modified)?;
        } else if kind.is_symlink() || kind.is_hard_link() {
            out.link(&name);
        }
        // Other entries (GNU long-name records, pax headers) are metadata.
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Kind, OnConflict, claim, conflicts, extract, extract_choosing, list, safe_relative};
    use crate::{ArchiveSpec, Format, Progress, create};
    use std::collections::HashSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Every format lists its files with their sizes, and folders; a limit
    /// cuts the list short.
    #[test]
    fn lists_contents_in_every_format() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("Projekt");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "Hallo").unwrap();
        fs::write(src.join("sub/b.bin"), vec![7u8; 3000]).unwrap();
        for format in Format::ALL {
            let archive = dir.path().join(format!("p.{}", format.extension()));
            let spec = ArchiveSpec {
                output: archive.clone(),
                format,
                level: format.default_level(),
                base: dir.path().to_path_buf(),
                entries: vec![src.clone()],
            };
            create(&spec, None, &Progress::new()).unwrap();
            let contents = list(&archive, 100, None).unwrap();
            assert!(!contents.truncated);
            let file = |name: &str| contents.entries.iter().find(|e| e.path.trim_end_matches('/') == name).map(|e| (e.size, e.is_dir));
            assert_eq!(file("Projekt/a.txt"), Some((5, false)), "{format:?}: {:?}", contents.entries);
            assert_eq!(file("Projekt/sub/b.bin"), Some((3000, false)), "{format:?}");
            assert_eq!(file("Projekt/sub").map(|(_, d)| d), Some(true), "{format:?}");
            assert!(list(&archive, 1, None).unwrap().truncated);
        }
    }

    #[test]
    fn names_and_paths() {
        assert_eq!(Kind::of(Path::new("a.TAR.gz")), Some(Kind::TarGz));
        assert_eq!(Kind::of(Path::new("x.7z")), Some(Kind::SevenZ));
        assert_eq!(Kind::of(Path::new("notes.txt")), None);
        assert_eq!(Kind::of(Path::new(".zip")), None);
        assert_eq!(Kind::stem(Path::new("Fotos 2024.tar.zst")), "Fotos 2024");
        assert_eq!(Kind::of(Path::new("Bericht.DOCX")), Some(Kind::Zip));
        assert_eq!(Kind::stem(Path::new("Bericht.DOCX")), "Bericht (DOCX)");
        // A Kelvin sign is no K (not for Windows either): no .kmz – and the
        // name is not cut inside it.
        assert_eq!(Kind::of(Path::new("Karte.\u{212A}mz")), None);
        assert_eq!(Kind::stem(Path::new("Karte.\u{212A}mz")), "Karte.\u{212A}mz");
        assert_eq!(Kind::stem(Path::new("\u{212A}arte.Kmz")), "\u{212A}arte (Kmz)");
        assert_eq!(safe_relative("a/b\\c.txt"), Some(PathBuf::from("a").join("b").join("c.txt")));
        assert_eq!(safe_relative("./a//b"), Some(PathBuf::from("a").join("b")));
        for bad in ["../x", "a/../../x", "/etc/passwd", "\\x", "C:\\x", "c:x", "", "./", "a/.../b"] {
            assert_eq!(safe_relative(bad), None, "{bad}");
        }
        // What Windows cannot hold is replaced, not skipped.
        assert_eq!(safe_relative("a/b:c/CON.txt"), Some(PathBuf::from("a").join("b_c").join("_CON.txt")));
    }

    /// Everything [`create`] writes comes out the same, in every format;
    /// nothing existing is overwritten.
    #[test]
    fn round_trip_in_every_format() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("Projekt");
        fs::create_dir_all(src.join("sub/leer")).unwrap();
        fs::write(src.join("a.txt"), "Hallo").unwrap();
        fs::write(src.join("sub/b.bin"), vec![7u8; 300_000]).unwrap();
        for format in Format::ALL {
            let archive = dir.path().join(format!("p.{}", format.extension()));
            let spec = ArchiveSpec {
                output: archive.clone(),
                format,
                level: format.default_level(),
                base: dir.path().to_path_buf(),
                entries: vec![src.clone()],
            };
            create(&spec, None, &Progress::new()).unwrap();

            let dest = dir.path().join(format!("out-{}", format.extension()));
            let done = extract(&archive, &dest, &Progress::new()).unwrap();
            assert_eq!((done.files, done.bytes), (2, 300_005), "{format:?}");
            assert_eq!(done.created, std::slice::from_ref(&dest));
            assert_eq!(fs::read_to_string(dest.join("Projekt/a.txt")).unwrap(), "Hallo");
            assert_eq!(fs::read(dest.join("Projekt/sub/b.bin")).unwrap().len(), 300_000);
            assert!(dest.join("Projekt/sub/leer").is_dir(), "{format:?}: empty folder");

            // Again into the same place: nothing is overwritten.
            fs::write(dest.join("Projekt/a.txt"), "geändert").unwrap();
            let again = extract(&archive, &dest, &Progress::new()).unwrap();
            assert_eq!(again.files, 0);
            assert_eq!(again.skipped.len(), 2);
            assert!(again.created.is_empty());
            assert_eq!(fs::read_to_string(dest.join("Projekt/a.txt")).unwrap(), "geändert");
        }
    }

    /// Times no system can hold – an archive may say anything – are left
    /// out; the files come out all the same.
    #[test]
    fn times_out_of_range() {
        let dir = tempfile::tempdir().unwrap();
        let tar_file = dir.path().join("zeit.tar");
        let mut tar = tar::Builder::new(fs::File::create(&tar_file).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_mtime(u64::MAX);
        header.set_entry_type(tar::EntryType::Regular);
        tar.append_data(&mut header, "spaet.txt", &b"Hallo"[..]).unwrap();
        tar.into_inner().unwrap();

        let sevenz_file = dir.path().join("zeit.7z");
        let mut sevenz = sevenz_rust2::ArchiveWriter::create(&sevenz_file).unwrap();
        let mut entry = sevenz_rust2::ArchiveEntry::new_file("spaet.txt");
        (entry.last_modified_date, entry.has_last_modified_date) = (u64::MAX.into(), true);
        sevenz.push_archive_entry(entry, Some(&b"Hallo"[..])).unwrap();
        sevenz.finish().unwrap();

        for archive in [tar_file, sevenz_file] {
            let dest = dir.path().join(format!("out-{}", archive.extension().unwrap().to_string_lossy()));
            assert_eq!(extract(&archive, &dest, &Progress::new()).unwrap().files, 1, "{archive:?}");
            assert_eq!(fs::read_to_string(dest.join("spaet.txt")).unwrap(), "Hallo");
        }
        assert_eq!(super::nt_time(116_444_736_000_000_000), Some(std::time::SystemTime::UNIX_EPOCH));
    }

    /// Paused, nothing is extracted; resumed, everything comes – in every
    /// format.
    #[test]
    fn paused_waits_and_resumed_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("Projekt");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "Hallo").unwrap();
        fs::write(src.join("sub/b.bin"), vec![7u8; 3000]).unwrap();
        for format in Format::ALL {
            let archive = dir.path().join(format!("p.{}", format.extension()));
            let spec = ArchiveSpec { output: archive.clone(), format, level: format.default_level(), base: dir.path().to_path_buf(), entries: vec![src.clone()] };
            create(&spec, None, &Progress::new()).unwrap();
            let dest = dir.path().join(format!("out-{}", format.extension()));
            let progress = std::sync::Arc::new(Progress::new());
            progress.pause();
            let worker = std::thread::spawn({
                let (archive, dest, progress) = (archive.clone(), dest.clone(), progress.clone());
                move || extract(&archive, &dest, &progress)
            });
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(!worker.is_finished(), "{format}: waits");
            assert!(!dest.join("Projekt/a.txt").exists() && !dest.join("Projekt/sub/b.bin").exists(), "{format}: nothing yet");
            progress.resume();
            assert_eq!(worker.join().unwrap().unwrap().files, 2, "{format}");
            assert_eq!(fs::read(dest.join("Projekt/sub/b.bin")).unwrap().len(), 3000, "{format}");
        }
    }

    /// Cancelling stops before the next file and deletes nothing – not even
    /// the folder that is already there.
    #[test]
    fn cancelling_only_stops() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "x").unwrap();
        let archive = dir.path().join("a.zip");
        let spec = ArchiveSpec {
            output: archive.clone(),
            format: Format::Zip,
            level: Format::Zip.default_level(),
            base: dir.path().to_path_buf(),
            entries: vec![dir.path().join("a.txt")],
        };
        create(&spec, None, &Progress::new()).unwrap();
        let dest = dir.path().join("out");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("vorher.txt"), "bleibt").unwrap();
        let progress = Progress::new();
        progress.cancel();
        let stopped = extract(&archive, &dest, &progress).unwrap_err();
        assert!(matches!(stopped.error, crate::ArchiveError::Cancelled));
        assert!(stopped.done.created.is_empty(), "nothing new to undo");
        assert_eq!(fs::read_to_string(dest.join("vorher.txt")).unwrap(), "bleibt");
        assert!(!dest.join("a.txt").exists());

        // Into a folder of its own: stopped, the folder made is what undo takes.
        let fresh = dir.path().join("neu");
        let stopped = extract(&archive, &fresh, &progress).unwrap_err();
        assert!(matches!(stopped.error, crate::ArchiveError::Cancelled));
        assert_eq!(stopped.done.created, std::slice::from_ref(&fresh));
        assert!(fresh.is_dir());
    }

    /// Gives a chunk, then cancels (`cancel`) or fails.
    struct Breaking<'a> {
        chunks: u32,
        cancel: Option<&'a Progress>,
    }

    impl std::io::Read for Breaking<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.chunks == 0 {
                return match self.cancel {
                    Some(progress) => {
                        progress.cancel();
                        buf[0] = b'x';
                        Ok(1)
                    }
                    None => Err(std::io::Error::other("kaputt")),
                };
            }
            self.chunks -= 1;
            buf[..4].copy_from_slice(b"halb");
            Ok(4)
        }
    }

    /// Cancelled or failed in the middle of a file: that file, cut off,
    /// goes (and out of `created`); the folder made for it and the file
    /// before it stay.
    #[test]
    fn a_cut_off_file_goes_and_nothing_else() {
        use super::Output;
        use std::collections::HashSet;
        let dir = tempfile::tempdir().unwrap();
        for cancel in [true, false] {
            let progress = Progress::new();
            let dest = dir.path().join(if cancel { "abgebrochen" } else { "kaputt" });
            fs::create_dir(&dest).unwrap();
            let mut out = Output { dest: dest.clone(), progress: &progress, done: Default::default(), new_dirs: HashSet::new(), choose: &|_| OnConflict::Skip };
            out.file("ganz.txt", &mut "fertig".as_bytes(), None).unwrap();
            let mut reader = Breaking { chunks: 2, cancel: cancel.then_some(&progress) };
            let result = out.file("neu/halb.txt", &mut reader, None);
            assert_eq!(matches!(result, Err(crate::ArchiveError::Cancelled)), cancel, "{result:?}");
            assert!(result.is_err());
            assert!(!dest.join("neu/halb.txt").exists(), "the cut-off file is gone");
            assert_eq!(fs::read_to_string(dest.join("ganz.txt")).unwrap(), "fertig", "what is whole stays");
            assert!(dest.join("neu").is_dir(), "its folder stays");
            assert_eq!(out.done.created, [dest.join("ganz.txt"), dest.join("neu")]);
        }
    }

    /// Replacing, cut off: what was there stays as it was, and nothing of
    /// the new one (written beside it) is left.
    #[test]
    fn a_cut_off_replacement_leaves_the_old_file() {
        use super::Output;
        use std::collections::HashSet;
        let dir = tempfile::tempdir().unwrap();
        let progress = Progress::new();
        fs::write(dir.path().join("x.txt"), "alt").unwrap();
        let replace = |_: &Path| OnConflict::Replace;
        let mut out = Output { dest: dir.path().to_path_buf(), progress: &progress, done: Default::default(), new_dirs: HashSet::new(), choose: &replace };
        let mut reader = Breaking { chunks: 2, cancel: None };
        assert!(out.file("x.txt", &mut reader, None).is_err());
        assert_eq!(fs::read_to_string(dir.path().join("x.txt")).unwrap(), "alt");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no part left");
        assert!(out.done.replaced.is_empty() && out.done.created.is_empty());
    }

    /// An archive `name` in `dir` of `files` (path, content), made from a
    /// folder of its own.
    fn archive_of(dir: &Path, name: &str, format: Format, files: &[(&str, &str)]) -> PathBuf {
        let src = dir.join(format!("{name}-quelle"));
        for (file, content) in files {
            let path = src.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let archive = dir.join(name);
        let entries = files.iter().map(|(file, _)| src.join(file)).collect();
        let spec = ArchiveSpec { output: archive.clone(), format, level: format.default_level(), base: src, entries };
        create(&spec, None, &Progress::new()).unwrap();
        archive
    }

    /// In every format: the files whose place is taken – by a file or a
    /// folder – with their sizes and times and those of what is there;
    /// not those whose place is free. Nothing is written.
    #[test]
    fn conflicts_are_the_places_taken() {
        let dir = tempfile::tempdir().unwrap();
        let files = [("a.txt", "neu a"), ("sub/b.txt", "neu b"), ("c.txt", "neu c"), ("d.txt", "neu d")];
        for format in Format::ALL {
            let archive = archive_of(dir.path(), &format!("p.{}", format.extension()), format, &files);
            let dest = dir.path().join(format!("hier-{}", format.extension()));
            fs::create_dir_all(dest.join("sub")).unwrap();
            fs::write(dest.join("a.txt"), "alt").unwrap();
            fs::write(dest.join("sub/b.txt"), "alt b, länger").unwrap();
            fs::create_dir(dest.join("c.txt")).unwrap();
            let mut found: Vec<_> = conflicts(&archive, &dest, None)
                .unwrap()
                .into_iter()
                .map(|c| {
                    assert!(c.modified.is_some() && c.existing_modified.is_some(), "{format:?}: {c:?}");
                    (c.entry, c.target, c.size, c.existing_size, c.existing_is_dir)
                })
                .collect();
            found.sort();
            let expected = [
                ("a.txt".to_string(), dest.join("a.txt"), 5, 3, false),
                ("c.txt".to_string(), dest.join("c.txt"), 5, 0, true),
                ("sub/b.txt".to_string(), dest.join("sub").join("b.txt"), 5, "alt b, länger".len() as u64, false),
            ];
            assert_eq!(found, expected, "{format:?}");
            assert!(!dest.join("d.txt").exists(), "nothing written");
            assert!(conflicts(&archive, &dir.path().join("leer"), None).unwrap().is_empty(), "a folder not there: none");
        }
    }

    /// Each file in the way as chosen: replaced (written over, not in
    /// `created` but in `replaced`), skipped, or kept beside the new one
    /// under a free name with a number; a folder in the way stays, even if
    /// "replace" was chosen. What is free comes out as ever.
    #[test]
    fn each_file_in_the_way_as_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let files = [("ersetzen.txt", "neu 1"), ("lassen.txt", "neu 2"), ("beide.txt", "neu 3"), ("ordner.txt", "neu 4"), ("frei.txt", "neu 5")];
        let archive = archive_of(dir.path(), "p.zip", Format::Zip, &files);
        let dest = dir.path().join("hier");
        fs::create_dir_all(dest.join("ordner.txt")).unwrap();
        for name in ["ersetzen.txt", "lassen.txt", "beide.txt"] {
            fs::write(dest.join(name), "alt").unwrap();
        }
        let choose = |path: &Path| match path.file_name().and_then(|n| n.to_str()) {
            Some("ersetzen.txt" | "ordner.txt") => OnConflict::Replace,
            Some("beide.txt") => OnConflict::KeepBoth,
            _ => OnConflict::Skip,
        };
        let done = extract_choosing(&archive, &dest, &Progress::new(), None, &choose).unwrap();
        let read = |name: &str| fs::read_to_string(dest.join(name)).unwrap();
        assert_eq!(read("ersetzen.txt"), "neu 1");
        assert_eq!(read("lassen.txt"), "alt");
        assert_eq!((read("beide.txt"), read("beide (2).txt")), ("alt".to_string(), "neu 3".to_string()));
        assert!(dest.join("ordner.txt").is_dir());
        assert_eq!(read("frei.txt"), "neu 5");
        assert_eq!(done.files, 3);
        assert_eq!(done.replaced, [dest.join("ersetzen.txt")]);
        let mut created = done.created.clone();
        created.sort();
        assert_eq!(created, [dest.join("beide (2).txt"), dest.join("frei.txt")], "what is new, not what was replaced");
        let mut skipped: Vec<_> = done.skipped.iter().map(|(path, _)| path.clone()).collect();
        skipped.sort();
        assert_eq!(skipped, [dest.join("lassen.txt"), dest.join("ordner.txt")]);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 6, "no part left");

        // Both kept once more: the next free number.
        let again = extract_choosing(&archive, &dest, &Progress::new(), None, &|_| OnConflict::KeepBoth).unwrap();
        assert_eq!(read("beide (3).txt"), "neu 3");
        assert!(again.replaced.is_empty());
    }

    /// A place taken meanwhile – by another archive extracted into the same
    /// folder at the same time, say – stays as it is and is no error; to
    /// keep both, each gets a name of its own, also when many want one at
    /// the same moment.
    #[test]
    fn a_place_taken_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let taken = dir.path().join("a.txt");
        fs::write(&taken, "alt").unwrap();
        assert!(claim(&taken, false).unwrap().is_none());
        assert_eq!(fs::read_to_string(&taken).unwrap(), "alt");
        for round in 0..20 {
            let wanted = dir.path().join(format!("r{round}.txt"));
            fs::write(&wanted, "alt").unwrap();
            let start = std::sync::Barrier::new(8);
            let names: HashSet<PathBuf> = std::thread::scope(|threads| {
                let each: Vec<_> = (0..8)
                    .map(|_| {
                        threads.spawn(|| {
                            start.wait();
                            claim(&wanted, true).unwrap().expect("a free name").0
                        })
                    })
                    .collect();
                each.into_iter().map(|thread| thread.join().unwrap()).collect()
            });
            assert_eq!(names.len(), 8, "round {round}: a name each");
            assert!(!names.contains(&wanted));
        }
    }

    /// Into a folder that has some of the archive's folders already: only
    /// what is new counts as created (undo takes only that away).
    #[test]
    fn created_is_only_what_is_new() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("Projekt");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "Hallo").unwrap();
        fs::write(src.join("sub/b.txt"), "Welt").unwrap();
        let archive = dir.path().join("p.zip");
        let spec = ArchiveSpec {
            output: archive.clone(),
            format: Format::Zip,
            level: Format::Zip.default_level(),
            base: dir.path().to_path_buf(),
            entries: vec![src.clone()],
        };
        create(&spec, None, &Progress::new()).unwrap();

        let dest = dir.path().join("hier");
        fs::create_dir_all(dest.join("Projekt")).unwrap();
        fs::write(dest.join("Projekt/eigen.txt"), "fremd").unwrap();
        let done = extract(&archive, &dest, &Progress::new()).unwrap();
        let mut created = done.created.clone();
        created.sort();
        assert_eq!(created, vec![dest.join("Projekt").join("a.txt"), dest.join("Projekt").join("sub")]);
    }
}
