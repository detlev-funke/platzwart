//! 7z: LZMA2 (level 1–9) or Copy (level 0).
//!
//! Small files are collected in memory and compressed together as solid blocks; larger files
//! are streamed as blocks of their own. LZMA2 runs multithreaded where the data is large enough
//! and the memory estimate allows it.
//!
//! The multithreaded encoder takes input several chunks ahead of the compression and waits for
//! its workers when its queue is full, so cancellation (and the end of a file) can lag behind by
//! up to one chunk's compression time. Chunks are kept at twice the dictionary size to bound
//! that.

use std::fs::File;
use std::io::{self, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::thread;

use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use sevenz_rust2::{
    ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, NtTime, SourceReader,
};

use super::Ctx;
use crate::source::{OUT_BUF, ReadFailure, Tracked};
use crate::walk::{Item, Kind};
use crate::{ArchiveError, Locking, Progress};

/// Files up to this size are read into memory and compressed in solid blocks.
const SMALL_FILE: u64 = 1024 * 1024;
/// A solid block of small files is compressed once it holds this much data.
const SOLID_BLOCK: u64 = 64 * 1024 * 1024;
/// Rough memory budget for the LZMA2 encoder threads of one block.
const MEMORY_BUDGET: u64 = 1024 * 1024 * 1024;
/// Dictionary sizes of the LZMA presets 0–9 (as in xz / lzma-rust2).
const PRESET_DICT: [u32; 10] = [
    1 << 18,
    1 << 20,
    1 << 21,
    1 << 22,
    1 << 22,
    1 << 23,
    1 << 23,
    1 << 24,
    1 << 25,
    1 << 26,
];

type Writer<'a> = ArchiveWriter<Output<'a>>;

/// The archive file. Fails writes once cancellation is requested: a multithreaded encoder that
/// waits for a worker then stops as soon as that worker delivers, instead of compressing the
/// rest of its queue first.
struct Output<'a> {
    inner: BufWriter<File>,
    progress: &'a Progress,
}

impl Write for Output<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.progress.is_cancelled() {
            return Err(io::Error::other("Archiving cancelled"));
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Seek for Output<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Small files waiting to be compressed together.
#[derive(Default)]
struct Batch<'a> {
    files: Vec<(&'a Item, Vec<u8>)>,
    bytes: u64,
}

/// Writes `items` as 7z; `locking`: each block encrypted with AES-256 (the
/// names too, if it says so).
pub(crate) fn write(
    file: File,
    items: &[Item],
    level: u32,
    ctx: &mut Ctx<'_>,
    locking: Option<&Locking>,
) -> Result<File, ArchiveError> {
    let failure = ReadFailure::default();
    let output = Output {
        inner: BufWriter::with_capacity(OUT_BUF, file),
        progress: ctx.progress,
    };
    let mut writer = Writer::new(output).map_err(|e| error(ctx, &failure, e))?;
    let methods = Methods::new(level, locking);
    if let Some(locking) = locking {
        // Set before any block: an archive of empty files only has its
        // names locked too.
        writer.set_content_methods(methods.for_size(0));
        writer.set_encrypt_header(locking.names);
    }
    let mut batch = Batch::default();
    for item in items {
        ctx.progress.check_cancel()?;
        match item.kind {
            Kind::Dir => {
                writer
                    .push_archive_entry::<&[u8]>(entry(item, true), None)
                    .map_err(|e| error(ctx, &failure, e))?;
            }
            Kind::File => {
                let Some(mut src) = ctx.open(item) else {
                    continue;
                };
                if src.is_empty() {
                    // An empty file has no stream in 7z.
                    writer
                        .push_archive_entry::<&[u8]>(entry(item, false), None)
                        .map_err(|e| error(ctx, &failure, e))?;
                    ctx.file_done(item, 0);
                } else if src.len <= SMALL_FILE {
                    let mut data = Vec::with_capacity(src.len as usize);
                    let limit = SMALL_FILE + 1;
                    match (&mut src.reader).take(limit).read_to_end(&mut data) {
                        Ok(_) if data.len() as u64 <= SMALL_FILE => {
                            batch.bytes += data.len() as u64;
                            batch.files.push((item, data));
                            if batch.bytes >= SOLID_BLOCK {
                                flush(&mut writer, &mut batch, &methods, ctx, &failure)?;
                            }
                        }
                        // It grew beyond the small-file limit: stream it after all.
                        Ok(_) => {
                            let reader = Cursor::new(data).chain(src.reader);
                            push_large(&mut writer, item, reader, src.len, &methods, ctx, &failure)?;
                        }
                        Err(err) => ctx.skip_file(item, 0, format!("Read error: {err}")),
                    }
                } else {
                    let len = src.len;
                    push_large(&mut writer, item, src, len, &methods, ctx, &failure)?;
                }
            }
        }
    }
    flush(&mut writer, &mut batch, &methods, ctx, &failure)?;
    ctx.progress.check_cancel()?;
    if locking.is_some() {
        // The header is encrypted with the methods set last: an IV of its
        // own, not the last block's.
        writer.set_content_methods(methods.for_size(0));
    }
    let output = writer.finish().map_err(|e| ctx.output_error(e))?;
    output
        .inner
        .into_inner()
        .map_err(|e| ctx.output_error(e.into_error()))
}

/// Compresses a large file as its own block, streaming it.
fn push_large<R: Read>(
    writer: &mut Writer<'_>,
    item: &Item,
    reader: R,
    len: u64,
    methods: &Methods,
    ctx: &mut Ctx<'_>,
    failure: &ReadFailure,
) -> Result<(), ArchiveError> {
    writer.set_content_methods(methods.for_size(len));
    let reader = Tracked::new(reader, item, ctx.progress, failure);
    let stored = writer
        .push_archive_entry(entry(item, false), Some(reader))
        .map_err(|e| error(ctx, failure, e))?;
    let size = stored.size;
    ctx.count_stored(size);
    Ok(())
}

/// Compresses the collected small files as one solid block.
fn flush(
    writer: &mut Writer<'_>,
    batch: &mut Batch<'_>,
    methods: &Methods,
    ctx: &mut Ctx<'_>,
    failure: &ReadFailure,
) -> Result<(), ArchiveError> {
    if batch.files.is_empty() {
        return Ok(());
    }
    let files = std::mem::take(&mut batch.files);
    let bytes = std::mem::take(&mut batch.bytes);
    writer.set_content_methods(methods.for_size(bytes));
    let count = files.len() as u64;
    let mut entries = Vec::with_capacity(files.len());
    let mut readers = Vec::with_capacity(files.len());
    for (item, data) in files {
        entries.push(entry(item, false));
        readers.push(SourceReader::new(Tracked::new(
            Cursor::new(data),
            item,
            ctx.progress,
            failure,
        )));
    }
    writer
        .push_archive_entries(entries, readers)
        .map_err(|e| error(ctx, failure, e))?;
    ctx.files += count;
    ctx.bytes_in += bytes;
    Ok(())
}

fn entry(item: &Item, is_dir: bool) -> ArchiveEntry {
    let mut entry = if is_dir {
        ArchiveEntry::new_directory(&item.name)
    } else {
        ArchiveEntry::new_file(&item.name)
    };
    if let Some(time) = item.mtime.and_then(|t| NtTime::try_from(t).ok()) {
        entry.last_modified_date = time;
        entry.has_last_modified_date = true;
    }
    entry.has_windows_attributes = true;
    entry.windows_attributes = attributes(item, is_dir);
    entry
}

/// Windows attributes as 7-Zip stores them; on Unix with the mode in the high 16 bits.
fn attributes(item: &Item, is_dir: bool) -> u32 {
    let mut attributes = if is_dir { 0x10 } else { 0x20 };
    if item.readonly {
        attributes |= 0x1;
    }
    #[cfg(windows)]
    if let Some(win) = item.win_attributes {
        attributes |= win & super::WIN_ATTRIBUTE_MASK;
    }
    if let Some(mode) = item.unix_mode {
        let file_type = if is_dir { 0o040000 } else { 0o100000 };
        attributes |= 0x8000 | ((file_type | mode) << 16);
    }
    attributes
}

/// The key derivation's rounds, 2 to the power of this: as strong as
/// 7-Zip's.
const KEY_ROUNDS: u8 = 19;

/// The coders of each block: the compression – where the archive is
/// locked, AES-256 over it.
struct Methods {
    level: u32,
    aes: Option<AesEncoderOptions>,
}

impl Methods {
    fn new(level: u32, locking: Option<&Locking>) -> Self {
        let aes = locking.map(|locking| {
            let mut aes = AesEncoderOptions::new(locking.password.sevenz());
            aes.num_cycles_power = KEY_ROUNDS;
            aes
        });
        Methods { level, aes }
    }

    /// For a block of `size` bytes.
    fn for_size(&self, size: u64) -> Vec<EncoderConfiguration> {
        let compress = method(self.level, size);
        match &self.aes {
            None => vec![compress],
            // One salt for all, so the key is derived once; a fresh IV for
            // each block.
            Some(aes) => {
                let mut block = aes.clone();
                block.iv = AesEncoderOptions::new(aes.password.clone()).iv;
                vec![block.into(), compress]
            }
        }
    }
}

/// The coder for a block of `size` bytes: Copy for level 0, otherwise LZMA2 with the dictionary
/// shrunk to the data (saves memory for small archives) and threads where they pay off.
fn method(level: u32, size: u64) -> EncoderConfiguration {
    if level == 0 {
        return EncoderConfiguration::new(EncoderMethod::COPY);
    }
    let level = level.min(9);
    let preset = PRESET_DICT[level as usize];
    let needed = size
        .max(1 << 16)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX);
    let dict = u64::from(preset).min(needed);
    // Independent chunks of 2× the dictionary (7-Zip uses 4×; smaller chunks cost a little
    // ratio but keep cancellation and progress responsive), at least 1 MiB, at most 64 MiB.
    let chunk = (dict * 2).clamp(1 << 20, 64 << 20);
    let per_thread = dict * 12 + chunk * 2;
    let cores = thread::available_parallelism().map_or(1, |n| n.get()) as u64;
    let threads = cores
        .min(MEMORY_BUDGET / per_thread)
        .min(size.div_ceil(chunk))
        .clamp(1, 64);
    let mut options = if threads > 1 {
        Lzma2Options::from_level_mt(level, threads as u32, chunk)
    } else {
        Lzma2Options::from_level(level)
    };
    options.set_dictionary_size(dict as u32);
    options.into()
}

/// Maps a 7z library error: cancellation first, then read errors of a source file (fatal here,
/// because the block is already partly written), then output errors.
fn error(ctx: &Ctx<'_>, failure: &ReadFailure, err: sevenz_rust2::Error) -> ArchiveError {
    if ctx.progress.is_cancelled() {
        return ArchiveError::Cancelled;
    }
    if let Some((path, err)) = failure.borrow_mut().take() {
        return ArchiveError::Io(path, err);
    }
    match err {
        sevenz_rust2::Error::Io(err, _) | sevenz_rust2::Error::FileOpen(err, _) => {
            ctx.output_error(err)
        }
        other => ctx.library_error(other.to_string()),
    }
}
