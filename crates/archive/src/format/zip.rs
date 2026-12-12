//! ZIP: Deflate (level 1–9) or Stored (level 0); Zip64 where sizes or offsets need it.

use std::fs::File;
use std::io::BufWriter;
use std::time::SystemTime;

use zip::result::ZipError;
use zip::write::{FullFileOptions, SimpleFileOptions};
use zip::{CompressionMethod, DateTime, ZipWriter};

use super::{Ctx, unix_secs};
use crate::{ArchiveError, Locking, Method};
use crate::source::{CopyError, OUT_BUF, copy};
use crate::walk::{Item, Kind};

/// From this (scanned or opened) size on an entry gets Zip64 headers. A little below 4 GiB, so a
/// file that grows a bit while it is read still fits.
const LARGE_FILE: u64 = u32::MAX as u64 - 64 * 1024 * 1024;

/// Writes `items` as ZIP; `locking`: each file encrypted with its password.
pub(crate) fn write(
    file: File,
    items: &[Item],
    level: u32,
    ctx: &mut Ctx<'_>,
    locking: Option<&Locking>,
) -> Result<File, ArchiveError> {
    let mut zip = ZipWriter::new(BufWriter::with_capacity(OUT_BUF, file));
    for item in items {
        ctx.progress.check_cancel()?;
        match item.kind {
            Kind::Dir => {
                zip.add_directory(item.name.as_str(), options(item, level, false))
                    .map_err(|e| zip_error(ctx, e))?;
            }
            Kind::File => {
                let Some(mut src) = ctx.open(item) else {
                    continue;
                };
                let large = src.len.max(item.size) >= LARGE_FILE;
                let options = locked(options(item, level, large), locking).map_err(|e| zip_error(ctx, e))?;
                zip.start_file(item.name.as_str(), options)
                    .map_err(|e| zip_error(ctx, e))?;
                let mut read = 0;
                match copy(&mut src.reader, &mut zip, u64::MAX, &mut read, ctx.progress) {
                    Ok(()) => ctx.file_done(item, read),
                    Err(CopyError::Read(err)) => {
                        // Nothing else depends on the entry yet, so it can be dropped cleanly.
                        zip.abort_file().map_err(|e| zip_error(ctx, e))?;
                        ctx.skip_file(item, read, format!("Read error: {err}"));
                    }
                    Err(CopyError::Write(err)) => return Err(ctx.output_error(err)),
                    Err(CopyError::Cancelled) => return Err(ArchiveError::Cancelled),
                }
            }
        }
    }
    let writer = zip.finish().map_err(|e| zip_error(ctx, e))?;
    writer
        .into_inner()
        .map_err(|e| ctx.output_error(e.into_error()))
}

fn options(item: &Item, level: u32, large: bool) -> FullFileOptions<'static, 'static> {
    let (method, compression_level) = if level == 0 {
        (CompressionMethod::Stored, None)
    } else {
        (CompressionMethod::Deflated, Some(i64::from(level)))
    };
    let mut options = SimpleFileOptions::default()
        .compression_method(method)
        .compression_level(compression_level)
        .last_modified_time(dos_time(item.mtime))
        .large_file(large);
    if let Some(mode) = item.unix_mode {
        options = options.unix_permissions(mode);
    }
    let options = options.into_full_options();
    // The DOS time in the header is local time with 2 s resolution; the extended timestamp
    // field adds the exact UTC time for extractors that read it.
    match item
        .mtime
        .and_then(|t| u32::try_from(unix_secs(Some(t))).ok())
    {
        Some(secs) if secs > 0 => options
            .clone()
            .with_extended_timestamp(Some(secs), None, None)
            .unwrap_or(options),
        _ => options,
    }
}

/// `options` with the encryption `locking` asks for (none: as they are).
fn locked<'k>(
    options: FullFileOptions<'static, 'static>,
    locking: Option<&'k Locking>,
) -> Result<FullFileOptions<'k, 'static>, ZipError> {
    use zip::unstable::write::FileOptionsExt as _;
    let Some(locking) = locking else { return Ok(options) };
    let password = locking.password.as_str();
    match locking.method {
        Method::ZipCrypto => options.with_deprecated_encryption(password.as_bytes()),
        Method::Aes(_) => Ok(options.with_aes_encryption(zip::AesMode::Aes256, password)),
    }
}

/// Local time as DOS date/time (1980-01-01 when unknown or out of range).
fn dos_time(time: Option<SystemTime>) -> DateTime {
    time.and_then(|t| {
        let local: chrono::DateTime<chrono::Local> = t.into();
        DateTime::try_from(local.naive_local()).ok()
    })
    .unwrap_or_default()
}

fn zip_error(ctx: &Ctx<'_>, err: ZipError) -> ArchiveError {
    match err {
        ZipError::Io(err) => ctx.output_error(err),
        other => ctx.library_error(other.to_string()),
    }
}
