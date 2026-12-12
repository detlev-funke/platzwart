//! Archives locked with a password: ZIP (the old ZipCrypto, or AES with 128,
//! 192 or 256 bits) and 7z (AES-256 – where its header is encrypted, the
//! names too). [`lock`] tells whether and how an archive is locked,
//! [`check_password`] whether a password opens it – before anything is
//! extracted, so a wrong one never leaves half a file behind.
//!
//! The password itself is kept in memory only: [`Password`] overwrites its
//! bytes when it is dropped and never shows them (`Debug` prints `…`).

use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use zeroize::Zeroizing;

use crate::ArchiveError;
use crate::extract::Kind;

/// A password for an archive. Overwritten in memory when dropped; `Debug`
/// does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(Zeroizing<String>);

impl Password {
    /// The password `text` (taken over; nothing else keeps a copy).
    pub fn new(text: impl Into<String>) -> Self {
        Password(Zeroizing::new(text.into()))
    }

    /// The password as typed.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// For 7z (UTF-16 inside).
    pub(crate) fn sevenz(&self) -> sevenz_rust2::Password {
        sevenz_rust2::Password::from(self.as_str())
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(…)")
    }
}

/// How the files of an archive are encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// ZIP's old encryption: weak, but every unzip opens it.
    ZipCrypto,
    /// AES with this many bits (ZIP: 128, 192 or 256; 7z: 256).
    Aes(u16),
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Method::ZipCrypto => f.write_str("ZipCrypto"),
            Method::Aes(bits) => write!(f, "AES-{bits}"),
        }
    }
}

/// How an archive is locked (see [`lock`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lock {
    /// The encryption (of the first file encrypted).
    pub method: Method,
    /// The names are encrypted too (7z): without the password not even
    /// what the archive holds can be listed.
    pub names: bool,
}

/// The 7z coder that encrypts.
const SEVENZ_AES: &[u8] = &[0x06, 0xF1, 0x07, 0x01];

/// Whether and how `archive` is locked; `None`: it opens without a
/// password. Reads the table of contents only (a tar archive: nothing, it
/// has no encryption of its own).
///
/// Blocking; run it on a background thread.
pub fn lock(archive: &Path) -> Result<Option<Lock>, ArchiveError> {
    let kind = Kind::of(archive).ok_or_else(|| ArchiveError::Archive(format!("\"{}\" is no known archive", archive.display())))?;
    match kind {
        Kind::Zip => {
            let mut zip = open_zip(archive)?;
            for ix in 0..zip.len() {
                let entry = zip.by_index_raw(ix).map_err(|e| ArchiveError::Archive(e.to_string()))?;
                if entry.encrypted() {
                    return Ok(Some(Lock { method: zip_method(entry.extra_data().as_deref()), names: false }));
                }
            }
            Ok(None)
        }
        Kind::SevenZ => {
            let mut file = open(archive)?;
            match sevenz_rust2::Archive::read(&mut file, &sevenz_rust2::Password::empty()) {
                Ok(read) => {
                    let encrypted = read.blocks.iter().any(|block| block.coders.iter().any(|coder| coder.encoder_method_id() == SEVENZ_AES));
                    Ok(encrypted.then_some(Lock { method: Method::Aes(256), names: false }))
                }
                Err(sevenz_rust2::Error::PasswordRequired) => Ok(Some(Lock { method: Method::Aes(256), names: true })),
                Err(err) => Err(sevenz_error(err)),
            }
        }
        Kind::Tar | Kind::TarGz | Kind::TarZst => Ok(None),
    }
}

/// The method of a ZIP entry that is encrypted, by its extra field: AES
/// has one of its own (0x9901, the key length in its fifth byte).
pub(crate) fn zip_method(extra: Option<&[u8]>) -> Method {
    let mut rest = extra.unwrap_or_default();
    while rest.len() >= 4 {
        let id = u16::from_le_bytes([rest[0], rest[1]]);
        let len = usize::from(u16::from_le_bytes([rest[2], rest[3]]));
        let Some(data) = rest.get(4..4 + len) else { break };
        if id == 0x9901 && len >= 5 {
            return Method::Aes(match data[4] {
                1 => 128,
                2 => 192,
                _ => 256,
            });
        }
        rest = &rest[4 + len..];
    }
    Method::ZipCrypto
}

/// How much of a file [`check_password`] decrypts at most to prove a
/// password by its checksum.
const PROOF: u64 = 64 * 1024 * 1024;

/// Of how many ZIP files [`check_password`] checks the check value.
const CHECK_VALUES: usize = 32;

/// Whether `password` opens `archive` (`true` also for one that is not
/// locked). Proven as far as the format lets: ZIP by each file's check
/// value and the checksum of the smallest file, 7z by the encrypted
/// header's checksum – or, with the names in the clear, by that of the
/// smallest file a block starts with. Decrypts at most a few dozen MiB.
///
/// Blocking; run it on a background thread.
pub fn check_password(archive: &Path, password: &Password) -> Result<bool, ArchiveError> {
    let kind = Kind::of(archive).ok_or_else(|| ArchiveError::Archive(format!("\"{}\" is no known archive", archive.display())))?;
    match kind {
        Kind::Zip => check_zip(archive, password),
        Kind::SevenZ => check_7z(archive, password),
        Kind::Tar | Kind::TarGz | Kind::TarZst => Ok(true),
    }
}

fn check_zip(archive: &Path, password: &Password) -> Result<bool, ArchiveError> {
    let mut zip = open_zip(archive)?;
    let mut smallest: Option<(usize, u64)> = None;
    for ix in 0..zip.len() {
        let entry = zip.by_index_raw(ix).map_err(|e| ArchiveError::Archive(e.to_string()))?;
        // An empty one proves nothing: no data, no checksum.
        if entry.encrypted() && !entry.is_dir() && entry.size() > 0 && smallest.is_none_or(|(_, size)| entry.size() < size) {
            smallest = Some((ix, entry.size()));
        }
    }
    // The check value of the first files (one byte for ZipCrypto, two for
    // AES) – a wrong password passes one of ZipCrypto's 1 in 256 times.
    // Not of all: AES derives a key for each file, a few thousand a second.
    let mut checked = 0;
    for ix in 0..zip.len() {
        let encrypted = zip.by_index_raw(ix).map_err(|e| ArchiveError::Archive(e.to_string()))?.encrypted();
        if !encrypted {
            continue;
        }
        checked += 1;
        if checked > CHECK_VALUES {
            break;
        }
        match zip.by_index_decrypt(ix, password.as_str().as_bytes()) {
            Ok(_) => {}
            Err(zip::result::ZipError::InvalidPassword) => return Ok(false),
            Err(err) => return Err(ArchiveError::Archive(err.to_string())),
        }
    }
    // The smallest one read through: its checksum (ZipCrypto) or its
    // authentication code (AES) does not pass with a wrong password.
    let Some((smallest, _)) = smallest else { return Ok(true) };
    let entry = match zip.by_index_decrypt(smallest, password.as_str().as_bytes()) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::InvalidPassword) => return Ok(false),
        Err(err) => return Err(ArchiveError::Archive(err.to_string())),
    };
    Ok(io::copy(&mut entry.take(PROOF), &mut io::sink()).is_ok())
}

fn check_7z(archive: &Path, password: &Password) -> Result<bool, ArchiveError> {
    let mut file = open(archive)?;
    let read = match sevenz_rust2::Archive::read(&mut file, &password.sevenz()) {
        Ok(read) => read,
        Err(err) => {
            // The names encrypted: their checksum failed – the password.
            // Else the archive is broken.
            let mut file = open(archive)?;
            return match sevenz_rust2::Archive::read(&mut file, &sevenz_rust2::Password::empty()) {
                Err(sevenz_rust2::Error::PasswordRequired) => Ok(false),
                _ => Err(sevenz_error(err)),
            };
        }
    };
    // The block whose first file is smallest: that file decrypted, and
    // its checksum checked (a wrong key gives what the decompression or
    // the checksum fails on).
    let first = (0..read.blocks.len())
        .filter(|&block| read.blocks[block].coders.iter().any(|coder| coder.encoder_method_id() == SEVENZ_AES))
        .filter_map(|block| {
            let start = read.stream_map.block_first_file_index[block];
            let size = read.files.get(start..)?.iter().find(|f| f.has_stream)?.size;
            // An empty one proves nothing (this writer gives it a block).
            if size == 0 {
                return None;
            }
            Some((block, size))
        })
        .min_by_key(|&(_, size)| size);
    let Some((block, _)) = first else { return Ok(true) };
    let pw = password.sevenz();
    let decoder = sevenz_rust2::BlockDecoder::new(1, block, &read, &pw, &mut file);
    let result = decoder.for_each_entries(&mut |entry, data| {
        if !entry.has_stream {
            return Ok(true);
        }
        io::copy(&mut data.take(PROOF), &mut io::sink()).map_err(sevenz_rust2::Error::MaybeBadPassword)?;
        Ok(false)
    });
    Ok(result.is_ok())
}

fn open(archive: &Path) -> Result<BufReader<File>, ArchiveError> {
    crate::extract::open_file(archive).map(BufReader::new).map_err(|e| ArchiveError::Io(archive.to_path_buf(), e))
}

fn open_zip(archive: &Path) -> Result<zip::ZipArchive<BufReader<File>>, ArchiveError> {
    zip::ZipArchive::new(open(archive)?).map_err(|e| ArchiveError::Archive(e.to_string()))
}

/// An error of the 7z reader: a password missing as such, the rest as text.
pub(crate) fn sevenz_error(err: sevenz_rust2::Error) -> ArchiveError {
    match err {
        sevenz_rust2::Error::PasswordRequired => ArchiveError::PasswordNeeded,
        other => ArchiveError::Archive(other.to_string()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Lock, Method, Password, check_password, lock};
    use crate::{ArchiveError, OnConflict, Progress, extract, extract_choosing, list, test};
    use std::fs;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};

    /// How a test archive is locked.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Made {
        Plain,
        ZipCrypto,
        ZipAes(zip::AesMode),
        /// 7z, AES-256; `true`: the names too.
        SevenZ(bool),
    }

    /// Bytes that do not compress: a byte changed among them changes what
    /// comes out.
    const fn noise() -> [u8; 70_000] {
        let mut out = [0u8; 70_000];
        let mut x: u32 = 12_345;
        let mut i = 0;
        while i < out.len() {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            out[i] = (x >> 16) as u8;
            i += 1;
        }
        out
    }

    static NOISE: [u8; 70_000] = noise();

    /// The files every test archive holds (one in a folder, one empty).
    pub(crate) static FILES: [(&str, &[u8]); 3] = [("liesmich.txt", b"Hallo, Welt"), ("daten/zahlen.bin", &NOISE), ("leer.txt", b"")];

    /// An archive `name` in `dir` of [`FILES`], locked as `made` with
    /// `password` – written by the libraries themselves, not by `create`.
    pub(crate) fn made(dir: &Path, name: &str, made: Made, password: &str) -> PathBuf {
        let path = dir.join(name);
        match made {
            Made::SevenZ(names) => {
                let mut writer = sevenz_rust2::ArchiveWriter::create(&path).unwrap();
                writer.set_content_methods(vec![
                    sevenz_rust2::encoder_options::AesEncoderOptions::new(password.into()).into(),
                    sevenz_rust2::EncoderMethod::LZMA2.into(),
                ]);
                writer.set_encrypt_header(names);
                for (file, content) in FILES {
                    writer.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file(file), Some(content)).unwrap();
                }
                writer.finish().unwrap();
            }
            Made::Plain | Made::ZipCrypto | Made::ZipAes(_) if name.ends_with(".7z") => {
                let mut writer = sevenz_rust2::ArchiveWriter::create(&path).unwrap();
                for (file, content) in FILES {
                    writer.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file(file), Some(content)).unwrap();
                }
                writer.finish().unwrap();
            }
            _ => {
                use zip::unstable::write::FileOptionsExt as _;
                let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
                let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
                let options = match made {
                    Made::ZipCrypto => options.with_deprecated_encryption(password.as_bytes()).unwrap(),
                    Made::ZipAes(mode) => options.with_aes_encryption(mode, password),
                    _ => options,
                };
                for (file, content) in FILES {
                    zip.start_file(file, options).unwrap();
                    zip.write_all(content).unwrap();
                }
                zip.finish().unwrap();
            }
        }
        path
    }

    /// Every way to lock, with the archive's name.
    pub(crate) const LOCKED: [(Made, &str); 5] = [
        (Made::ZipCrypto, "zipcrypto.zip"),
        (Made::ZipAes(zip::AesMode::Aes128), "aes128.zip"),
        (Made::ZipAes(zip::AesMode::Aes256), "aes256.zip"),
        (Made::SevenZ(false), "inhalt.7z"),
        (Made::SevenZ(true), "namen.7z"),
    ];

    /// What lies in `dir`, all the way down (files only).
    fn files_in(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.path().is_dir() {
                found.extend(files_in(&entry.path()));
            } else {
                found.push(entry.path());
            }
        }
        found
    }

    /// A password shows in no `Debug` output.
    #[test]
    fn a_password_is_never_shown() {
        let password = Password::new("Geheim-123");
        assert_eq!(format!("{password:?}"), "Password(…)");
        assert!(!format!("{:?}", Some(&password)).contains("Geheim"));
        assert_eq!(password.as_str(), "Geheim-123");
    }

    /// How each archive is locked – also that plain ones are not.
    #[test]
    fn the_lock_of_each_kind() {
        let dir = tempfile::tempdir().unwrap();
        let expect = |made: Made| match made {
            Made::ZipCrypto => Lock { method: Method::ZipCrypto, names: false },
            Made::ZipAes(zip::AesMode::Aes128) => Lock { method: Method::Aes(128), names: false },
            Made::ZipAes(_) => Lock { method: Method::Aes(256), names: false },
            Made::SevenZ(names) => Lock { method: Method::Aes(256), names },
            Made::Plain => unreachable!(),
        };
        for (how, name) in LOCKED {
            let archive = made(dir.path(), name, how, "richtig");
            assert_eq!(lock(&archive).unwrap(), Some(expect(how)), "{name}");
        }
        for name in ["offen.zip", "offen.7z"] {
            let archive = made(dir.path(), name, Made::Plain, "");
            assert_eq!(lock(&archive).unwrap(), None, "{name}");
            assert!(check_password(&archive, &Password::new("egal")).unwrap(), "{name}: opens with anything");
        }
        assert_eq!(Method::Aes(256).to_string(), "AES-256");
        assert_eq!(Method::ZipCrypto.to_string(), "ZipCrypto");
    }

    /// The right password opens each; wrong ones do not – also those that
    /// get past ZipCrypto's check value (1 in 256): the checksum of a file
    /// read through catches them.
    #[test]
    fn only_the_right_password_passes() {
        let dir = tempfile::tempdir().unwrap();
        for (how, name) in LOCKED {
            let archive = made(dir.path(), name, how, "richtig");
            assert!(check_password(&archive, &Password::new("richtig")).unwrap(), "{name}");
            let wrong = if matches!(how, Made::SevenZ(_)) { 3 } else { 600 };
            for n in 0..wrong {
                assert!(!check_password(&archive, &Password::new(format!("falsch{n}"))).unwrap(), "{name}: falsch{n}");
            }
            assert!(!check_password(&archive, &Password::new("")).unwrap(), "{name}: empty");
        }
    }

    /// Extracted with the password, everything comes out as it went in;
    /// without one – or with a wrong one – nothing is written.
    #[test]
    fn extracting_needs_the_right_password() {
        let dir = tempfile::tempdir().unwrap();
        for (how, name) in LOCKED {
            let archive = made(dir.path(), name, how, "richtig");
            let none = dir.path().join(format!("ohne-{name}"));
            let stopped = extract(&archive, &none, &Progress::new()).unwrap_err();
            assert!(matches!(stopped.error, ArchiveError::PasswordNeeded), "{name}: {:?}", stopped.error);
            assert!(files_in(&none).is_empty(), "{name}: nothing without a password");

            let wrong = dir.path().join(format!("falsch-{name}"));
            let stopped = extract_choosing(&archive, &wrong, &Progress::new(), Some(&Password::new("falsch")), &|_| OnConflict::Skip).unwrap_err();
            assert!(matches!(stopped.error, ArchiveError::WrongPassword), "{name}: {:?}", stopped.error);
            assert!(files_in(&wrong).is_empty(), "{name}: nothing with a wrong password");

            let dest = dir.path().join(format!("aus-{name}"));
            let done = extract_choosing(&archive, &dest, &Progress::new(), Some(&Password::new("richtig")), &|_| OnConflict::Skip).unwrap();
            assert_eq!(done.files, 3, "{name}");
            for (file, content) in super::tests::FILES {
                assert_eq!(fs::read(dest.join(file)).unwrap(), content, "{name}: {file}");
            }
        }
    }

    /// A wrong password that gets past ZipCrypto's check value of a file
    /// (one in 256 do) is caught by its checksum: the file cut off goes, and
    /// it is a wrong password, not a broken archive.
    #[test]
    fn a_wrong_password_past_the_check_value() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("eins.zip");
        {
            use zip::unstable::write::FileOptionsExt as _;
            let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            let options = zip::write::SimpleFileOptions::default().with_deprecated_encryption(b"richtig").unwrap();
            zip.start_file("geheim.txt", options).unwrap();
            zip.write_all(&[42u8; 5000]).unwrap();
            zip.finish().unwrap();
        }
        let mut zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
        let sneaky = (0..10_000)
            .map(|n| format!("falsch{n}"))
            .find(|candidate| zip.by_index_decrypt(0, candidate.as_bytes()).is_ok())
            .expect("one in 256 gets past the check value");
        assert!(!check_password(&archive, &Password::new(sneaky.as_str())).unwrap(), "the checksum tells");
        let dest = dir.path().join("aus");
        let stopped = extract_choosing(&archive, &dest, &Progress::new(), Some(&Password::new(sneaky.as_str())), &|_| OnConflict::Skip).unwrap_err();
        assert!(matches!(stopped.error, ArchiveError::WrongPassword), "{:?}", stopped.error);
        assert!(files_in(&dest).is_empty(), "the file cut off is gone");
    }

    /// 7z gives an empty file a block of its own: a wrong key decodes it
    /// without a fault about once in 256 tries (the garbage starts with
    /// "end") – that proves nothing, the check takes a file with data.
    #[test]
    fn an_empty_file_proves_no_password() {
        let dir = tempfile::tempdir().unwrap();
        let archive = made(dir.path(), "inhalt.7z", Made::SevenZ(false), "richtig");
        let mut file = fs::File::open(&archive).unwrap();
        let read = sevenz_rust2::Archive::read(&mut file, &sevenz_rust2::Password::empty()).unwrap();
        let empty = read.files.iter().position(|f| f.name() == "leer.txt").unwrap();
        let block = (0..read.blocks.len()).find(|&b| read.stream_map.block_first_file_index[b] == empty).expect("a block of its own");
        let sneaky = (0..10_000)
            .map(|n| format!("falsch{n}"))
            .find(|candidate| {
                let key = sevenz_rust2::Password::from(candidate.as_str());
                sevenz_rust2::BlockDecoder::new(1, block, &read, &key, &mut file)
                    .for_each_entries(&mut |_, data| {
                        std::io::copy(data, &mut std::io::sink())?;
                        Ok(true)
                    })
                    .is_ok()
            })
            .expect("one in 256 decodes the empty block");
        assert!(!check_password(&archive, &Password::new(sneaky.as_str())).unwrap(), "{sneaky}: a file with data tells");
        let dest = dir.path().join("aus");
        let stopped = extract_choosing(&archive, &dest, &Progress::new(), Some(&Password::new(sneaky.as_str())), &|_| OnConflict::Skip).unwrap_err();
        assert!(matches!(stopped.error, ArchiveError::WrongPassword), "{:?}", stopped.error);
    }

    /// Listing: ZIP and 7z with the names in the clear list without a
    /// password, marking what is encrypted; 7z with its names encrypted
    /// needs the right one.
    #[test]
    fn listing_locked_archives() {
        let dir = tempfile::tempdir().unwrap();
        for (how, name) in LOCKED {
            let archive = made(dir.path(), name, how, "richtig");
            let names = matches!(how, Made::SevenZ(true));
            match list(&archive, 100, None) {
                Ok(contents) => {
                    assert!(!names, "{name}: listed without the password");
                    assert!(contents.entries.iter().filter(|e| !e.is_dir && e.size > 0).all(|e| e.encrypted), "{name}: {:?}", contents.entries);
                    assert!(contents.lock.is_some(), "{name}");
                }
                Err(err) => assert!(names && matches!(err, ArchiveError::PasswordNeeded), "{name}: {err:?}"),
            }
            if names {
                assert!(matches!(list(&archive, 100, Some(&Password::new("falsch"))), Err(ArchiveError::WrongPassword)));
                assert!(matches!(crate::conflicts(&archive, dir.path(), None), Err(ArchiveError::PasswordNeeded)));
            }
            let contents = list(&archive, 100, Some(&Password::new("richtig"))).unwrap();
            assert_eq!(contents.entries.len(), 3, "{name}");
            assert_eq!(contents.lock, lock(&archive).unwrap(), "{name}");
        }
        let plain = made(dir.path(), "offen.zip", Made::Plain, "");
        let contents = list(&plain, 100, None).unwrap();
        assert!(contents.lock.is_none() && contents.entries.iter().all(|e| !e.encrypted));
    }

    /// Testing reads each file through and writes nothing: whole archives
    /// pass – locked ones with their password –, a damaged file is named.
    #[test]
    fn testing_finds_what_is_broken() {
        let dir = tempfile::tempdir().unwrap();
        for (how, name) in LOCKED.into_iter().chain([(Made::Plain, "offen.zip"), (Made::Plain, "offen.7z")]) {
            let archive = made(dir.path(), name, how, "richtig");
            let before = files_in(dir.path()).len();
            let tested = test(&archive, &Progress::new(), Some(&Password::new("richtig"))).unwrap();
            assert!(tested.ok(), "{name}: {:?}", tested.broken);
            assert_eq!((tested.files, tested.bytes), (3, 70_011), "{name}");
            assert_eq!(files_in(dir.path()).len(), before, "{name}: nothing written");
            if !matches!(how, Made::Plain) {
                assert!(matches!(test(&archive, &Progress::new(), None), Err(ArchiveError::PasswordNeeded)), "{name}");
            }
        }
        // A byte changed in the middle of the big file's data.
        for name in ["offen.zip", "offen.7z", "aes256.zip"] {
            let archive = dir.path().join(name);
            let mut bytes = fs::read(&archive).unwrap();
            let at = if name.ends_with(".7z") {
                40
            } else {
                let mut zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
                let entry = zip.by_index_raw(1).unwrap();
                (entry.data_start().unwrap() + entry.compressed_size() / 2) as usize
            };
            bytes[at] ^= 0x55;
            let broken = dir.path().join(format!("kaputt-{name}"));
            fs::write(&broken, bytes).unwrap();
            let tested = test(&broken, &Progress::new(), Some(&Password::new("richtig"))).unwrap();
            assert!(!tested.ok(), "{name}: the damage is found");
            assert!(tested.files < 3, "{name}: {tested:?}");
        }
        // Cancelled: stops, as an error.
        let progress = Progress::new();
        progress.cancel();
        assert!(matches!(test(&dir.path().join("offen.zip"), &progress, None), Err(ArchiveError::Cancelled)));
    }

    /// Archives made here locked with a password – ZIP with AES-256 or
    /// ZipCrypto, 7z with AES-256, its names too or not – say how they are
    /// locked, open with their password only and hold what was packed; 7z
    /// derives its key in 2^19 rounds, as 7-Zip does. tar cannot be locked,
    /// nor ZIP's names, nor with an empty password: nothing is written then.
    #[test]
    fn archives_made_here_open_with_their_password_only() {
        use crate::{ArchiveSpec, Format, Locking, create_locked};
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("quelle");
        for (file, content) in FILES {
            let path = source.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
        }
        let spec = |name: &str, format: Format| ArchiveSpec {
            output: dir.path().join(name),
            format,
            level: 6,
            base: dir.path().to_path_buf(),
            entries: vec![source.clone()],
        };
        let locking = |password: &str, method: Method, names: bool| Locking { password: Password::new(password), method, names };
        let ways = [
            (Format::Zip, Method::Aes(256), false, "aes.zip"),
            (Format::Zip, Method::ZipCrypto, false, "zipcrypto.zip"),
            (Format::SevenZ, Method::Aes(256), false, "inhalt.7z"),
            (Format::SevenZ, Method::Aes(256), true, "namen.7z"),
        ];
        for (format, method, names, name) in ways {
            let output = dir.path().join(name);
            create_locked(&spec(name, format), None, &Progress::new(), Some(&locking("Richtig-7", method, names))).unwrap();
            assert_eq!(lock(&output).unwrap(), Some(Lock { method, names }), "{name}");
            assert!(check_password(&output, &Password::new("Richtig-7")).unwrap(), "{name}");
            assert!(!check_password(&output, &Password::new("Falsch-7")).unwrap(), "{name}");
            let dest = dir.path().join(format!("aus-{name}"));
            extract_choosing(&output, &dest, &Progress::new(), Some(&Password::new("Richtig-7")), &|_| OnConflict::Skip).unwrap();
            for (file, content) in FILES {
                assert_eq!(fs::read(dest.join("quelle").join(file)).unwrap(), content, "{name}: {file}");
            }
            let without = extract(&output, &dir.path().join(format!("ohne-{name}")), &Progress::new()).unwrap_err();
            assert!(matches!(without.error, ArchiveError::PasswordNeeded), "{name}: {:?}", without.error);
        }

        let mut file = fs::File::open(dir.path().join("inhalt.7z")).unwrap();
        let read = sevenz_rust2::Archive::read(&mut file, &sevenz_rust2::Password::empty()).unwrap();
        let aes: Vec<u8> = read
            .blocks
            .iter()
            .flat_map(|block| block.coders.iter())
            .filter(|coder| coder.encoder_method_id() == super::SEVENZ_AES)
            .map(|coder| coder.properties()[0] & 0x3F)
            .collect();
        assert!(!aes.is_empty() && aes.iter().all(|&rounds| rounds == 19), "{aes:?}");

        for (name, format, locking) in [
            ("x.tar.gz", Format::TarGz, locking("Richtig-7", Method::Aes(256), false)),
            ("namen.zip", Format::Zip, locking("Richtig-7", Method::Aes(256), true)),
            ("leer.7z", Format::SevenZ, locking("", Method::Aes(256), false)),
            ("leer.zip", Format::Zip, locking("", Method::Aes(256), false)),
        ] {
            assert!(create_locked(&spec(name, format), None, &Progress::new(), Some(&locking)).is_err(), "{name}");
            assert!(!dir.path().join(name).exists(), "{name}: nothing written");
        }
    }
}
