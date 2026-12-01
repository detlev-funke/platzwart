//! tar (GNU format: long names, large files) compressed with gzip or Zstandard.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::thread;

use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{Builder, EntryType, Header};

use super::{Ctx, unix_secs};
use crate::ArchiveError;
use crate::source::{CopyError, OUT_BUF, copy};
use crate::walk::{Item, Kind};

const BLOCK: u64 = 512;
/// zstd job size for the slow levels (≥ 10) with multiple workers.
const ZSTD_JOB_SIZE: u32 = 4 * 1024 * 1024;

pub(crate) fn write_gz(
    file: File,
    items: &[Item],
    level: u32,
    ctx: &mut Ctx<'_>,
) -> Result<File, ArchiveError> {
    let gz = GzEncoder::new(
        BufWriter::with_capacity(OUT_BUF, file),
        Compression::new(level),
    );
    let gz = write_tar(gz, items, ctx)?;
    let buffered = gz.finish().map_err(|e| ctx.output_error(e))?;
    buffered
        .into_inner()
        .map_err(|e| ctx.output_error(e.into_error()))
}

pub(crate) fn write_zst(
    file: File,
    items: &[Item],
    level: u32,
    ctx: &mut Ctx<'_>,
) -> Result<File, ArchiveError> {
    let level = i32::try_from(level).unwrap_or(zstd::DEFAULT_COMPRESSION_LEVEL);
    let mut zst = zstd::Encoder::new(BufWriter::with_capacity(OUT_BUF, file), level)
        .map_err(|e| ctx.output_error(e))?;
    zst.include_checksum(true)
        .map_err(|e| ctx.output_error(e))?;
    let workers = zstd_workers(level);
    if workers > 1 {
        // Not fatal: without multithreading support zstd simply compresses on this thread.
        if zst.multithread(workers).is_ok() && level >= 10 {
            // The default job size (4× the window, 32 MiB at level 19) would make cancelling
            // wait for a running job for many seconds; zstd cannot abort a job.
            let _ = zst.set_parameter(zstd::zstd_safe::CParameter::JobSize(ZSTD_JOB_SIZE));
        }
    }
    let zst = write_tar(zst, items, ctx)?;
    let buffered = zst.finish().map_err(|e| ctx.output_error(e))?;
    buffered
        .into_inner()
        .map_err(|e| ctx.output_error(e.into_error()))
}

/// Worker threads for zstd; fewer for the memory-hungry high levels.
fn zstd_workers(level: i32) -> u32 {
    let cores = thread::available_parallelism().map_or(1, |n| n.get());
    let cap = if level >= 16 { 4 } else { 8 };
    u32::try_from(cores.min(cap)).unwrap_or(1)
}

fn write_tar<W: Write>(writer: W, items: &[Item], ctx: &mut Ctx<'_>) -> Result<W, ArchiveError> {
    let mut builder = Builder::new(writer);
    for item in items {
        ctx.progress.check_cancel()?;
        let mut header = Header::new_gnu();
        header.set_mtime(unix_secs(item.mtime));
        header.set_mode(mode(item));
        header.set_uid(0);
        header.set_gid(0);
        let name = match item.kind {
            Kind::Dir => format!("{}/", item.name),
            Kind::File => item.name.clone(),
        };
        // Non-ASCII and long names go into a PAX header (UTF-8 by definition, understood by
        // GNU tar, bsdtar/libarchive, 7-Zip); the classic header then gets an ASCII stand-in.
        // Without it, Windows' tar.exe decodes UTF-8 names with the ANSI code page.
        let header_name = if name.is_ascii() && name.len() < 100 {
            name
        } else {
            builder
                .append_pax_extensions([("path", name.as_bytes())])
                .map_err(|e| ctx.output_error(e))?;
            fallback_name(&name)
        };
        match item.kind {
            Kind::Dir => {
                header.set_entry_type(EntryType::Directory);
                header.set_size(0);
                builder
                    .append_data(&mut header, header_name, io::empty())
                    .map_err(|e| ctx.output_error(e))?;
            }
            Kind::File => {
                let Some(mut src) = ctx.open(item) else {
                    continue;
                };
                // The header declares the size at open time; exactly that many bytes follow.
                let size = src.len;
                header.set_entry_type(EntryType::Regular);
                header.set_size(size);
                // Writes only the header; the data follows below.
                builder
                    .append_data(&mut header, header_name, io::empty())
                    .map_err(|e| ctx.output_error(e))?;
                let out = builder.get_mut();
                let mut read = 0;
                match copy(&mut src.reader, out, size, &mut read, ctx.progress) {
                    Ok(()) => {}
                    // The header is already written, so the entry cannot be dropped any more.
                    Err(CopyError::Read(err)) => {
                        return Err(ArchiveError::Io(item.path.clone(), err));
                    }
                    Err(CopyError::Write(err)) => return Err(ctx.output_error(err)),
                    Err(CopyError::Cancelled) => return Err(ArchiveError::Cancelled),
                }
                if read < size {
                    // The file shrank after it was opened: pad to the declared size.
                    write_zeros(out, size - read).map_err(|e| ctx.output_error(e))?;
                    ctx.note(
                        item,
                        "Datei wurde während des Archivierens kürzer; der Rest ist mit Nullen \
                         aufgefüllt"
                            .to_owned(),
                    );
                }
                let rem = size % BLOCK;
                if rem != 0 {
                    write_zeros(out, BLOCK - rem).map_err(|e| ctx.output_error(e))?;
                }
                ctx.file_done(item, read);
            }
        }
    }
    builder.into_inner().map_err(|e| ctx.output_error(e))
}

/// An ASCII name of at most 98 bytes for the classic header of an entry whose real name is in a
/// PAX header (only shown by tools that do not understand PAX).
fn fallback_name(name: &str) -> String {
    let is_dir = name.ends_with('/');
    let ascii: String = name
        .trim_end_matches('/')
        .chars()
        .map(|c| if c.is_ascii() && c != '\0' { c } else { '_' })
        .take(97)
        .collect();
    let mut out = ascii
        .split('/')
        .map(|part| match part {
            "" | "." | ".." => "_",
            part => part,
        })
        .collect::<Vec<_>>()
        .join("/");
    if is_dir {
        out.push('/');
    }
    out
}

fn write_zeros(out: &mut impl Write, mut n: u64) -> io::Result<()> {
    let zeros = [0u8; 8192];
    while n > 0 {
        let chunk = n.min(zeros.len() as u64) as usize;
        out.write_all(&zeros[..chunk])?;
        n -= chunk as u64;
    }
    Ok(())
}

fn mode(item: &Item) -> u32 {
    if let Some(mode) = item.unix_mode {
        return mode;
    }
    match (item.kind, item.readonly) {
        (Kind::Dir, false) => 0o755,
        (Kind::Dir, true) => 0o555,
        (Kind::File, false) => 0o644,
        (Kind::File, true) => 0o444,
    }
}
