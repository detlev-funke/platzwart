//! Archives locked with a password, for tests – this crate's and the
//! window's (feature `test-support`). Written by the libraries themselves,
//! as other programs write them.

use std::io::Write as _;
use std::path::Path;

/// How a test archive is locked.
#[derive(Clone, Copy, Debug)]
pub enum Locked {
    /// ZIP, ZipCrypto.
    ZipCrypto,
    /// ZIP, AES-256.
    ZipAes,
    /// 7z, AES-256.
    SevenZ {
        /// The names encrypted too.
        names: bool,
    },
}

/// Writes the archive `path` of `files` (name with `/`, content), locked
/// as `locked` with `password`. Panics on failure (tests only).
pub fn locked(path: &Path, files: &[(&str, &[u8])], locked: Locked, password: &str) {
    match locked {
        Locked::SevenZ { names } => {
            let mut writer = sevenz_rust2::ArchiveWriter::create(path).unwrap();
            writer.set_content_methods(vec![
                sevenz_rust2::encoder_options::AesEncoderOptions::new(password.into()).into(),
                sevenz_rust2::EncoderMethod::LZMA2.into(),
            ]);
            writer.set_encrypt_header(names);
            for (name, content) in files {
                writer.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file(name), Some(*content)).unwrap();
            }
            writer.finish().unwrap();
        }
        Locked::ZipCrypto | Locked::ZipAes => {
            use zip::unstable::write::FileOptionsExt as _;
            let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
            let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            let options = match locked {
                Locked::ZipCrypto => options.with_deprecated_encryption(password.as_bytes()).unwrap(),
                _ => options.with_aes_encryption(zip::AesMode::Aes256, password),
            };
            for (name, content) in files {
                zip.start_file(*name, options).unwrap();
                zip.write_all(content).unwrap();
            }
            zip.finish().unwrap();
        }
    }
}
