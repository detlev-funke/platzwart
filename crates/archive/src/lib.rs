//! Creates archives (ZIP, 7z, tar.gz, tar.zst) from a selection of files and folders, and
//! extracts them again ([`extract`], also ZIP containers like docx or epub).
//!
//! The entry point is [`create`]. It is blocking and meant to run on a background thread; a UI
//! watches the shared [`Progress`] and may cancel through it.
//!
//! The work happens in two phases:
//!
//! 1. **Scan**: the selected entries are walked (applying the optional [`Filter`]) and the totals
//!    in [`Progress`] are filled in.
//! 2. **Write**: the archive is written to a temporary file next to [`ArchiveSpec::output`]
//!    (`<name>.part`), which is renamed to the final name once it is complete. On an error or on
//!    cancellation the temporary file is deleted, so a partial archive never appears under the
//!    final name and an existing file there is only replaced by a complete archive.
//!
//! Files that cannot be opened or read (permission denied, locked by another process, deleted
//! after the scan) are skipped and reported in [`Summary::skipped`]. Errors while writing the
//! archive abort the whole operation.
//!
//! Two neighbours live here because of what they share with archives:
//!
//! - [`read_document`] reads the text of Office and OpenDocument files (docx, pptx, xlsx, odt …)
//!   for the preview – they are ZIP containers, read with the same ZIP reader.
//! - [`gpg`] encrypts and decrypts files with the installed GnuPG – the archive dialog seals an
//!   archive with it once it is written.

#![warn(missing_docs)]

mod document;
pub mod gpg;
mod extract;
mod format;
mod password;
mod paths;
mod progress;
mod source;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
mod walk;

use std::fmt;
use std::io;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

pub use document::{Block, Document, is_document, read_document};
pub use extract::{
    ArchiveEntry, Conflict, Contents, Extracted, Kind as ExtractKind, OnConflict, Stopped, Tested, conflicts, extract, extract_choosing, list, test,
};
pub use password::{Lock, Method, Password, check_password, lock};
pub use paths::common_base;
pub use progress::{Phase, Progress};

/// Archive formats that [`create`] can write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// ZIP with Deflate (level 0 stores without compression). Uses Zip64 where needed.
    Zip,
    /// 7z with LZMA2 (level 0 stores without compression), solid blocks for small files.
    SevenZ,
    /// POSIX tar (GNU extensions for long names and large files), compressed with gzip.
    TarGz,
    /// POSIX tar (GNU extensions for long names and large files), compressed with Zstandard.
    TarZst,
}

impl Format {
    /// All formats, in the order a UI would list them.
    pub const ALL: [Format; 4] = [Format::Zip, Format::SevenZ, Format::TarGz, Format::TarZst];

    /// File extension without the leading dot (`"zip"`, `"7z"`, `"tar.gz"`, `"tar.zst"`).
    pub fn extension(&self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::SevenZ => "7z",
            Format::TarGz => "tar.gz",
            Format::TarZst => "tar.zst",
        }
    }

    /// Short display name (`"ZIP"`, `"7z"`, `"tar.gz"`, `"tar.zst"`).
    pub fn label(&self) -> &'static str {
        match self {
            Format::Zip => "ZIP",
            Format::SevenZ => "7z",
            Format::TarGz => "tar.gz",
            Format::TarZst => "tar.zst",
        }
    }

    /// Valid compression levels. Where the range starts at 0, level 0 stores the data without
    /// compression (ZIP: Stored, 7z: Copy, gzip: uncompressed deflate blocks).
    pub fn level_range(&self) -> RangeInclusive<u32> {
        match self {
            Format::Zip | Format::SevenZ | Format::TarGz => 0..=9,
            Format::TarZst => 1..=19,
        }
    }

    /// A sensible default level (ZIP/gzip: 6, 7z: 5 like 7-Zip's "normal", zstd: 3).
    pub fn default_level(&self) -> u32 {
        match self {
            Format::Zip | Format::TarGz => 6,
            Format::SevenZ => 5,
            Format::TarZst => 3,
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// What to archive, where and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSpec {
    /// The archive file to create. An existing file is replaced once the new archive is complete.
    pub output: PathBuf,
    /// Which kind of archive to write.
    pub format: Format,
    /// Compression level within [`Format::level_range`]; 0 stores where the format supports it.
    pub level: u32,
    /// Entries are stored relative to this folder (see [`common_base`]).
    pub base: PathBuf,
    /// Absolute files and/or folders below `base`; folders are added recursively. Entries that
    /// lie inside another entry are only added once. An entry equal to `base` (a folder) adds the
    /// folder's contents without the folder itself.
    pub entries: Vec<PathBuf>,
}

/// Decides which files and folders are archived. Called with the path and metadata of every
/// candidate (the selected entries themselves included); returning `false` excludes it, and an
/// excluded folder is skipped entirely.
pub type Filter = dyn Fn(&Path, &std::fs::Metadata) -> bool + Send + Sync;

/// Result of a successful [`create`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Number of files stored (directories not counted).
    pub files: u64,
    /// Uncompressed bytes of all stored files.
    pub bytes_in: u64,
    /// Size of the archive file.
    pub bytes_out: u64,
    /// Files or folders that were left out or are incomplete, with a (German) reason.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Errors that abort [`create`]. A partial archive is never left behind.
#[derive(Debug)]
#[non_exhaustive]
pub enum ArchiveError {
    /// Cancelled through [`Progress::cancel`].
    Cancelled,
    /// I/O error on the given path (usually the archive being written).
    Io(PathBuf, io::Error),
    /// The given entry does not lie below [`ArchiveSpec::base`].
    InvalidBase(PathBuf),
    /// The compression level is outside [`Format::level_range`].
    #[allow(missing_docs)]
    InvalidLevel { format: Format, level: u32 },
    /// The archive library reported an error that is not an I/O error.
    Archive(String),
    /// The archive is locked with a password (see [`lock`]), and none was
    /// given.
    PasswordNeeded,
    /// The password given does not open the archive.
    WrongPassword,
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArchiveError::Cancelled => f.write_str("Archiving cancelled"),
            ArchiveError::Io(path, err) => {
                write!(f, "I/O error on \"{}\": {err}", path.display())
            }
            ArchiveError::InvalidBase(path) => {
                write!(
                    f,
                    "\"{}\" is not inside the archive's base folder",
                    path.display()
                )
            }
            ArchiveError::InvalidLevel { format, level } => {
                let range = format.level_range();
                write!(
                    f,
                    "Compression level {level} is not valid for {format} (allowed: {}–{})",
                    range.start(),
                    range.end()
                )
            }
            ArchiveError::Archive(msg) => write!(f, "Error writing the archive: {msg}"),
            ArchiveError::PasswordNeeded => f.write_str("The archive is locked with a password"),
            ArchiveError::WrongPassword => f.write_str("The password is not right"),
        }
    }
}

impl std::error::Error for ArchiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ArchiveError::Io(_, err) => Some(err),
            _ => None,
        }
    }
}

/// A password to lock a new archive with, and how (see [`create_locked`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locking {
    /// What opens it.
    pub password: Password,
    /// ZIP: [`Method::Aes`]`(256)`, or [`Method::ZipCrypto`] – weak, but
    /// every unzip opens it (Windows Explorer too). 7z: `Aes(256)`.
    pub method: Method,
    /// 7z: the names encrypted too (ZIP cannot).
    pub names: bool,
}

/// Creates the archive described by `spec`.
///
/// Blocking; run it on a background thread and watch `progress`. Use a fresh [`Progress`] for
/// every call: if it is already cancelled, nothing is written and `Err(Cancelled)` is returned.
pub fn create(
    spec: &ArchiveSpec,
    filter: Option<&Filter>,
    progress: &Progress,
) -> Result<Summary, ArchiveError> {
    create_locked(spec, filter, progress, None)
}

/// [`create`], the archive locked with a password where `locking` says:
/// ZIP with AES-256 or ZipCrypto, 7z with AES-256 – the key derived as
/// strongly as 7-Zip does (2^19 rounds of SHA-256), the names encrypted too
/// if asked. tar has no encryption of its own (GnuPG seals it instead):
/// locking it is an error, as is an empty password.
pub fn create_locked(
    spec: &ArchiveSpec,
    filter: Option<&Filter>,
    progress: &Progress,
    locking: Option<&Locking>,
) -> Result<Summary, ArchiveError> {
    if let Some(locking) = locking {
        let fits = matches!(
            (spec.format, locking.method, locking.names),
            (Format::Zip, Method::Aes(256) | Method::ZipCrypto, false) | (Format::SevenZ, Method::Aes(256), _)
        );
        if !fits {
            return Err(ArchiveError::Archive(format!("{} cannot be locked as asked", spec.format.extension())));
        }
        if locking.password.as_str().is_empty() {
            return Err(ArchiveError::Archive("The password is empty".into()));
        }
    }
    if !spec.format.level_range().contains(&spec.level) {
        return Err(ArchiveError::InvalidLevel {
            format: spec.format,
            level: spec.level,
        });
    }
    progress.set_phase(Phase::Scanning);
    let roots = walk::resolve_entries(&spec.base, &spec.entries)?;
    progress.check_cancel()?;

    let scan = walk::scan(&roots, &spec.output, filter, progress)?;
    progress.check_cancel()?;

    progress.set_phase(Phase::Writing);
    let mut ctx = format::Ctx::new(progress, &spec.output, scan.skipped);
    let (part, file) = source::PartFile::create(&spec.output)?;
    let file = match spec.format {
        Format::Zip => format::zip::write(file, &scan.items, spec.level, &mut ctx, locking)?,
        Format::SevenZ => format::sevenz::write(file, &scan.items, spec.level, &mut ctx, locking)?,
        Format::TarGz => format::tar::write_gz(file, &scan.items, spec.level, &mut ctx)?,
        Format::TarZst => format::tar::write_zst(file, &scan.items, spec.level, &mut ctx)?,
    };
    progress.check_cancel()?;
    progress.set_current(String::new());
    let bytes_out = part.finish(file, &spec.output)?;
    progress.set_phase(Phase::Finished);

    Ok(Summary {
        files: ctx.files,
        bytes_in: ctx.bytes_in,
        bytes_out,
        skipped: ctx.skipped,
    })
}
