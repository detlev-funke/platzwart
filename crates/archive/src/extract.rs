//! Extracting archives (ZIP, 7z, tar, tar.gz, tar.zst) into a folder – also
//! the many formats that are ZIP inside: Office (docx, xlsx, pptx),
//! OpenDocument, EPUB, Java and Android packages, NuGet, VSIX, wheels, MSIX.
//!
//! Safe by construction: entry paths that would leave the target folder
//! (absolute paths, `..`, drive letters) are skipped, links are not created,
//! and existing files are never overwritten (they are reported as skipped).
//! Cancelling, or an error, only stops: nothing after it is extracted, and
//! what is written whole stays. The one file it broke off in – made just
//! then by this call – is removed, so no cut-off file stays under a real
//! name. Nothing else is ever deleted.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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

/// Extracts `archive` into the folder `dest` (created if missing).
///
/// Blocking; run it on a background thread and watch `progress`: its bytes
/// are those read from the archive file, against the archive's size.
pub fn extract(archive: &Path, dest: &Path, progress: &Progress) -> Result<Extracted, Stopped> {
    let stopped = |error: ArchiveError| Stopped { error, done: Extracted::default() };
    let kind = Kind::of(archive)
        .ok_or_else(|| stopped(ArchiveError::Archive(format!("\"{}\" is no known archive", archive.display()))))?;
    let io_err = |path: &Path| {
        let path = path.to_path_buf();
        move |err: io::Error| stopped(ArchiveError::Io(path, err))
    };
    let file = File::open(archive).map_err(io_err(archive))?;
    let size = file.metadata().map_err(io_err(archive))?.len();
    progress.add_total(0, size);
    progress.set_phase(Phase::Writing);
    let dest_existed = dest.exists();
    fs::create_dir_all(dest).map_err(io_err(dest))?;

    let mut out = Output { dest: dest.to_path_buf(), progress, done: Extracted::default(), new_dirs: HashSet::new() };
    let source = Counting { inner: file, progress };
    let result = match kind {
        Kind::Zip => read_zip(source, &mut out),
        Kind::SevenZ => read_7z(source, &mut out),
        Kind::Tar => read_tar(source, &mut out),
        Kind::TarGz => read_tar(flate2::read::MultiGzDecoder::new(source), &mut out),
        Kind::TarZst => match zstd::stream::read::Decoder::new(source) {
            Ok(decoder) => read_tar(decoder, &mut out),
            Err(err) => Err(ArchiveError::Io(archive.to_path_buf(), err)),
        },
    };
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
        Err(error) => Err(Stopped { error, done }),
    }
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
        if path.exists() {
            self.done.skipped.push((path, "exists already".into()));
            return Ok(());
        }
        self.make_parents(&path, false)?;
        self.progress.set_current(name.to_string());
        let mut file = File::create_new(&path).map_err(|e| ArchiveError::Io(path.clone(), e))?;
        self.note_created(&path, false);
        let written = match write_entry(&mut file, reader, name, &path, self.progress) {
            Ok(written) => written,
            Err(err) => {
                // Cut off (cancelled, or the archive or the disk failed): this
                // one file, made just now by `create_new`, goes again – the
                // only thing extracting ever removes.
                drop(file);
                let _ = fs::remove_file(&path);
                self.done.created.retain(|p| p != &path);
                return Err(err);
            }
        };
        if let Some(modified) = modified {
            let _ = file.set_modified(modified);
        }
        self.done.files += 1;
        self.done.bytes += written;
        Ok(())
    }

    fn link(&mut self, name: &str) {
        self.done.skipped.push((PathBuf::from(name), "link".into()));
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
}

/// What [`list`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    /// What was listed, up to the limit.
    pub entries: Vec<ArchiveEntry>,
    /// There are more entries than the limit.
    pub truncated: bool,
}

/// The entries of `archive` (up to `limit`), without extracting anything:
/// ZIP and 7z from their table of contents; tar is read through.
pub fn list(archive: &Path, limit: usize) -> Result<Contents, ArchiveError> {
    let kind = Kind::of(archive).ok_or_else(|| ArchiveError::Archive(format!("\"{}\" is no known archive", archive.display())))?;
    let open = || File::open(archive).map_err(|e| ArchiveError::Io(archive.to_path_buf(), e));
    let failed = |e: &dyn std::fmt::Display| ArchiveError::Archive(e.to_string());
    let mut contents = Contents::default();
    let mut add = |entry: ArchiveEntry| {
        if contents.entries.len() >= limit {
            contents.truncated = true;
            return false;
        }
        contents.entries.push(entry);
        true
    };
    match kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(io::BufReader::new(open()?)).map_err(|e| failed(&e))?;
            for ix in 0..zip.len() {
                let entry = zip.by_index_raw(ix).map_err(|e| failed(&e))?;
                let path = entry.name().map_err(|e| failed(&e))?.into_owned();
                if !add(ArchiveEntry { size: entry.size(), is_dir: entry.is_dir(), path }) {
                    break;
                }
            }
        }
        Kind::SevenZ => {
            let reader = sevenz_rust2::ArchiveReader::new(open()?, sevenz_rust2::Password::empty()).map_err(|e| failed(&e))?;
            for entry in &reader.archive().files {
                let is_dir = entry.is_directory();
                if !add(ArchiveEntry { path: entry.name().to_string(), size: if is_dir { 0 } else { entry.size() }, is_dir }) {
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
                if !add(ArchiveEntry { path, size: if kind.is_dir() { 0 } else { entry.size() }, is_dir: kind.is_dir() }) {
                    break;
                }
            }
        }
    }
    Ok(contents)
}

fn read_zip<R: Read + Seek>(source: R, out: &mut Output) -> Result<(), ArchiveError> {
    let mut zip = zip::ZipArchive::new(source).map_err(|e| ArchiveError::Archive(e.to_string()))?;
    for ix in 0..zip.len() {
        out.progress.check_cancel()?;
        let mut entry = zip.by_index(ix).map_err(|e| ArchiveError::Archive(e.to_string()))?;
        let name = entry.name().map_err(|e| ArchiveError::Archive(e.to_string()))?.into_owned();
        if entry.is_dir() {
            out.dir(&name)?;
        } else if entry.is_symlink() {
            out.link(&name);
        } else {
            let modified = entry
                .last_modified()
                .and_then(|t| chrono::NaiveDateTime::try_from(t).ok())
                .and_then(|t| t.and_local_timezone(chrono::Local).earliest())
                .map(SystemTime::from);
            out.file(&name, &mut entry, modified)?;
        }
    }
    Ok(())
}

fn read_7z<R: Read + Seek>(source: R, out: &mut Output) -> Result<(), ArchiveError> {
    let mut reader = sevenz_rust2::ArchiveReader::new(source, sevenz_rust2::Password::empty())
        .map_err(|e| ArchiveError::Archive(e.to_string()))?;
    let mut failure = None;
    let result = reader.for_each_entries(|entry, data| {
        let step = if entry.is_directory() {
            out.dir(entry.name())
        } else {
            let modified = entry.has_last_modified_date.then(|| nt_time(entry.last_modified_date.into())).flatten();
            out.file(entry.name(), data, modified)
        };
        match step {
            Ok(()) => Ok(true),
            Err(err) => {
                failure = Some(err);
                Ok(false)
            }
        }
    });
    if let Some(err) = failure {
        return Err(err);
    }
    result.map_err(|e| ArchiveError::Archive(e.to_string()))
}

/// A Windows file time (100 ns since 1601), if the system can hold it – an
/// archive may say anything (sevenz's own conversion panics then).
fn nt_time(ticks: u64) -> Option<SystemTime> {
    const TO_1970: std::time::Duration = std::time::Duration::from_secs(11_644_473_600);
    let since_1601 = std::time::Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    SystemTime::UNIX_EPOCH.checked_sub(TO_1970)?.checked_add(since_1601)
}

fn read_tar<R: Read>(source: R, out: &mut Output) -> Result<(), ArchiveError> {
    let mut tar = tar::Archive::new(source);
    let entries = tar.entries().map_err(|e| ArchiveError::Archive(e.to_string()))?;
    for entry in entries {
        out.progress.check_cancel()?;
        let mut entry = entry.map_err(|e| ArchiveError::Archive(e.to_string()))?;
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            out.dir(&name)?;
        } else if kind.is_file() || kind.is_contiguous() {
            let modified = entry.header().mtime().ok().and_then(|s| SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(s)));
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
    use super::{Kind, extract, list, safe_relative};
    use crate::{ArchiveSpec, Format, Progress, create};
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
            let contents = list(&archive, 100).unwrap();
            assert!(!contents.truncated);
            let file = |name: &str| contents.entries.iter().find(|e| e.path.trim_end_matches('/') == name).map(|e| (e.size, e.is_dir));
            assert_eq!(file("Projekt/a.txt"), Some((5, false)), "{format:?}: {:?}", contents.entries);
            assert_eq!(file("Projekt/sub/b.bin"), Some((3000, false)), "{format:?}");
            assert_eq!(file("Projekt/sub").map(|(_, d)| d), Some(true), "{format:?}");
            assert!(list(&archive, 1).unwrap().truncated);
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
            let mut out = Output { dest: dest.clone(), progress: &progress, done: Default::default(), new_dirs: HashSet::new() };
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
