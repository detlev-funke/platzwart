//! Creates archives from a temporary tree in every format and reads them back.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use platzwart_archive::{
    ArchiveError, ArchiveSpec, Filter, Format, Phase, Progress, Summary, common_base, create,
};
use tempfile::TempDir;

/// 2021-06-15 12:34:56 UTC (even seconds, so the DOS time in ZIP is exact).
const MTIME: u64 = 1_623_760_496;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Dir,
    File(Vec<u8>),
}

type Listing = BTreeMap<String, Node>;

struct Tree {
    tmp: TempDir,
}

impl Tree {
    /// ```text
    /// src/
    ///   a.txt  empty.txt  größe.txt  big.dat (1.5 MiB)  skip.log
    ///   empty_dir/
    ///   nested/medium.txt (300 KiB)
    ///   nested/deeper/b.bin
    /// ```
    fn new() -> Self {
        let tmp = tempfile::Builder::new()
            .prefix("platzwart-archive-test")
            .tempdir()
            .unwrap();
        let tree = Tree { tmp };
        for (name, node) in Self::expected_files() {
            let path = tree.src().join(&name);
            match node {
                Node::Dir => fs::create_dir_all(&path).unwrap(),
                Node::File(data) => {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(&path, data).unwrap();
                }
            }
        }
        let file = File::options()
            .write(true)
            .open(tree.src().join("a.txt"))
            .unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(MTIME))
            .unwrap();
        tree
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn src(&self) -> PathBuf {
        self.root().join("src")
    }

    fn out_dir(&self) -> PathBuf {
        let dir = self.root().join("out");
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Contents relative to `src` (directories included).
    fn expected_files() -> Listing {
        let mut big = Vec::with_capacity(1536 * 1024);
        let mut x: u32 = 0x1234_5678;
        while big.len() < 1536 * 1024 {
            // xorshift: hardly compressible, so the data really goes through several chunks.
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            big.extend_from_slice(&x.to_le_bytes());
        }
        let medium: Vec<u8> = (0..300 * 1024)
            .map(|i| b"Platzwart archiviert Dateien. "[i % 30])
            .collect();
        let bin: Vec<u8> = (0..2560).map(|i| (i % 256) as u8).collect();
        let mut files = Listing::new();
        files.insert("a.txt".into(), Node::File(b"hello world\n".to_vec()));
        files.insert("empty.txt".into(), Node::File(Vec::new()));
        files.insert(
            "größe.txt".into(),
            Node::File("Größe: 42 m²\n".as_bytes().to_vec()),
        );
        files.insert("big.dat".into(), Node::File(big));
        files.insert("skip.log".into(), Node::File(b"log".to_vec()));
        files.insert("empty_dir".into(), Node::Dir);
        files.insert("nested".into(), Node::Dir);
        files.insert("nested/medium.txt".into(), Node::File(medium));
        files.insert("nested/deeper".into(), Node::Dir);
        files.insert("nested/deeper/b.bin".into(), Node::File(bin));
        files
    }

    /// The expected listing when `src` itself is archived (names prefixed with `src/`).
    fn expected_with_prefix() -> Listing {
        let mut listing: Listing = Self::expected_files()
            .into_iter()
            .map(|(name, node)| (format!("src/{name}"), node))
            .collect();
        listing.insert("src".into(), Node::Dir);
        listing
    }
}

fn spec(
    tree: &Tree,
    format: Format,
    level: u32,
    base: PathBuf,
    entries: Vec<PathBuf>,
) -> ArchiveSpec {
    ArchiveSpec {
        output: tree
            .out_dir()
            .join(format!("test-{level}.{}", format.extension())),
        format,
        level,
        base,
        entries,
    }
}

fn run(spec: &ArchiveSpec, filter: Option<&Filter>) -> Summary {
    let progress = Progress::new();
    let summary = create(spec, filter, &progress).unwrap();
    assert_eq!(progress.phase(), Phase::Finished);
    assert_eq!(progress.files_done(), progress.total_files());
    assert_eq!(progress.bytes_done(), progress.total_bytes());
    assert_eq!(progress.fraction(), 1.0);
    assert_eq!(summary.bytes_out, fs::metadata(&spec.output).unwrap().len());
    assert_no_part_files(spec.output.parent().unwrap());
    summary
}

fn assert_no_part_files(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            !name.to_string_lossy().ends_with(".part"),
            "left-over temporary file {name:?}"
        );
    }
}

fn check_name(name: &str) {
    assert!(!name.contains('\\'), "backslash in {name:?}");
    assert!(!name.starts_with('/'), "absolute name {name:?}");
    assert!(
        !name.split('/').any(|c| c == ".." || c == "."),
        "relative component in {name:?}"
    );
}

/// Reads an archive into name → node; also returns the stored mtime of `mtime_of`.
fn read_archive(format: Format, path: &Path, mtime_of: &str) -> (Listing, Option<u64>) {
    let mut listing = Listing::new();
    let mut mtime = None;
    let mut add = |raw_name: String, is_dir: bool, data: Vec<u8>| {
        check_name(&raw_name);
        let name = raw_name.trim_end_matches('/').to_owned();
        let node = if is_dir { Node::Dir } else { Node::File(data) };
        assert!(
            listing.insert(name, node).is_none(),
            "duplicate {raw_name:?}"
        );
    };
    match format {
        Format::Zip => {
            let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
            for i in 0..zip.len() {
                let mut file = zip.by_index(i).unwrap();
                let name = file.name().unwrap().into_owned();
                if name.trim_end_matches('/') == mtime_of {
                    let ext = file.extra_data_fields().find_map(|f| match f {
                        zip::ExtraField::ExtendedTimestamp(ts) => ts.mod_time(),
                        _ => None,
                    });
                    mtime = ext.map(u64::from);
                    // The DOS time is local time.
                    let local: chrono::DateTime<chrono::Local> =
                        (SystemTime::UNIX_EPOCH + Duration::from_secs(MTIME)).into();
                    let expected = zip::DateTime::try_from(local.naive_local()).unwrap();
                    assert_eq!(file.last_modified(), Some(expected));
                }
                let is_dir = file.is_dir();
                let mut data = Vec::new();
                file.read_to_end(&mut data).unwrap();
                add(name, is_dir, data);
            }
        }
        Format::SevenZ => {
            let mut reader =
                sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty()).unwrap();
            reader
                .for_each_entries(|entry, r| {
                    let mut data = Vec::new();
                    r.read_to_end(&mut data)?;
                    if entry.name() == mtime_of && entry.has_last_modified_date {
                        let time: SystemTime = entry.last_modified_date().into();
                        mtime = Some(
                            time.duration_since(SystemTime::UNIX_EPOCH)
                                .unwrap()
                                .as_secs(),
                        );
                    }
                    add(entry.name().to_owned(), entry.is_directory(), data);
                    Ok(true)
                })
                .unwrap();
        }
        Format::TarGz | Format::TarZst => {
            let file = File::open(path).unwrap();
            let decoder: Box<dyn Read> = if format == Format::TarGz {
                Box::new(flate2::read::GzDecoder::new(file))
            } else {
                Box::new(zstd::Decoder::new(file).unwrap())
            };
            let mut archive = tar::Archive::new(decoder);
            for entry in archive.entries().unwrap() {
                let mut entry = entry.unwrap();
                let name = String::from_utf8(entry.path_bytes().into_owned()).unwrap();
                if name.trim_end_matches('/') == mtime_of {
                    mtime = Some(entry.header().mtime().unwrap());
                }
                let is_dir = entry.header().entry_type().is_dir();
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                add(name, is_dir, data);
            }
        }
    }
    (listing, mtime)
}

fn file_count(listing: &Listing) -> u64 {
    listing
        .values()
        .filter(|n| matches!(n, Node::File(_)))
        .count() as u64
}

fn byte_count(listing: &Listing) -> u64 {
    listing
        .values()
        .map(|n| match n {
            Node::File(data) => data.len() as u64,
            Node::Dir => 0,
        })
        .sum()
}

#[test]
fn roundtrip_all_formats_and_levels() {
    let tree = Tree::new();
    let expected = Tree::expected_with_prefix();
    for format in Format::ALL {
        let range = format.level_range();
        let mut levels = vec![format.default_level(), *range.start(), *range.end()];
        levels.dedup();
        for level in levels {
            let spec = spec(
                &tree,
                format,
                level,
                tree.root().to_owned(),
                vec![tree.src()],
            );
            let summary = run(&spec, None);
            assert!(
                summary.skipped.is_empty(),
                "{format} {level}: {:?}",
                summary.skipped
            );
            assert_eq!(summary.files, file_count(&expected), "{format} {level}");
            assert_eq!(summary.bytes_in, byte_count(&expected), "{format} {level}");

            let (listing, mtime) = read_archive(format, &spec.output, "src/a.txt");
            assert_eq!(listing, expected, "{format} level {level}");
            assert_eq!(mtime, Some(MTIME), "{format} level {level}: mtime");
        }
    }
}

#[test]
fn filter_excludes_files_and_whole_folders() {
    let tree = Tree::new();
    let filter: &Filter = &|path: &Path, meta: &fs::Metadata| {
        let is_log = path.extension().is_some_and(|e| e == "log");
        let is_deeper = meta.is_dir() && path.file_name().is_some_and(|n| n == "deeper");
        !is_log && !is_deeper
    };
    let mut expected = Tree::expected_with_prefix();
    expected.retain(|name, _| !name.ends_with(".log") && !name.contains("deeper"));
    assert!(expected.contains_key("src/nested"));

    for format in Format::ALL {
        let spec = spec(
            &tree,
            format,
            format.default_level(),
            tree.root().to_owned(),
            vec![tree.src()],
        );
        let summary = run(&spec, Some(filter));
        assert_eq!(summary.files, file_count(&expected));
        let (listing, _) = read_archive(format, &spec.output, "");
        assert_eq!(listing, expected, "{format}");
    }
}

#[test]
fn several_entries_relative_to_common_base() {
    let tree = Tree::new();
    let src = tree.src();
    // `nested/medium.txt` lies inside the selected `nested` folder and is stored only once.
    let entries = vec![
        src.join("nested"),
        src.join("a.txt"),
        src.join("nested").join("medium.txt"),
        src.join("größe.txt"),
    ];
    let base = common_base(&entries).unwrap();
    assert_eq!(base, src);

    let all = Tree::expected_files();
    let mut expected = Listing::new();
    for name in [
        "a.txt",
        "größe.txt",
        "nested",
        "nested/medium.txt",
        "nested/deeper",
        "nested/deeper/b.bin",
    ] {
        expected.insert(name.to_owned(), all[name].clone());
    }
    for format in Format::ALL {
        let spec = spec(
            &tree,
            format,
            format.default_level(),
            base.clone(),
            entries.clone(),
        );
        run(&spec, None);
        let (listing, mtime) = read_archive(format, &spec.output, "a.txt");
        assert_eq!(listing, expected, "{format}");
        assert_eq!(mtime, Some(MTIME), "{format}");
    }
}

#[test]
fn entry_equal_to_base_stores_folder_contents() {
    let tree = Tree::new();
    for format in Format::ALL {
        let spec = spec(
            &tree,
            format,
            format.default_level(),
            tree.src(),
            vec![tree.src()],
        );
        run(&spec, None);
        let (listing, _) = read_archive(format, &spec.output, "");
        assert_eq!(listing, Tree::expected_files(), "{format}");
    }
}

#[test]
fn output_inside_archived_folder_is_left_out_and_replaced() {
    let tree = Tree::new();
    let output = tree.src().join("self.zip");
    fs::write(&output, b"old archive").unwrap();
    let spec = ArchiveSpec {
        output: output.clone(),
        format: Format::Zip,
        level: 6,
        base: tree.root().to_owned(),
        entries: vec![tree.src()],
    };
    run(&spec, None);
    let (listing, _) = read_archive(Format::Zip, &output, "");
    assert_eq!(listing, Tree::expected_with_prefix());
}

#[test]
fn everything_filtered_out_gives_empty_archive() {
    let tree = Tree::new();
    let filter: &Filter = &|_: &Path, _: &fs::Metadata| false;
    for format in Format::ALL {
        let spec = spec(
            &tree,
            format,
            format.default_level(),
            tree.root().to_owned(),
            vec![tree.src()],
        );
        let summary = run(&spec, Some(filter));
        assert_eq!(summary.files, 0);
        let (listing, _) = read_archive(format, &spec.output, "");
        assert!(listing.is_empty(), "{format}");
    }
}

#[test]
fn missing_entry_is_reported_as_skipped() {
    let tree = Tree::new();
    let missing = tree.src().join("gibt-es-nicht.txt");
    let spec = spec(
        &tree,
        Format::TarZst,
        3,
        tree.src(),
        vec![tree.src().join("a.txt"), missing.clone()],
    );
    let summary = run(&spec, None);
    assert_eq!(summary.files, 1);
    assert_eq!(summary.skipped.len(), 1);
    assert_eq!(summary.skipped[0].0, missing);
}

#[test]
fn entry_outside_base_is_invalid() {
    let tree = Tree::new();
    let base = tree.src().join("nested");
    for entry in [
        tree.src().join("a.txt"),
        base.join("..").join("a.txt"),
        tree.root().join("other"),
    ] {
        let spec = spec(&tree, Format::Zip, 6, base.clone(), vec![entry.clone()]);
        let err = create(&spec, None, &Progress::new()).unwrap_err();
        match err {
            ArchiveError::InvalidBase(path) => assert_eq!(path, entry),
            other => panic!("expected InvalidBase, got {other:?}"),
        }
        assert!(!spec.output.exists());
        assert_no_part_files(spec.output.parent().unwrap());
    }
}

#[test]
fn level_outside_range_is_invalid() {
    let tree = Tree::new();
    for (format, level) in [
        (Format::Zip, 10),
        (Format::SevenZ, 10),
        (Format::TarZst, 0),
        (Format::TarZst, 20),
    ] {
        let spec = spec(
            &tree,
            format,
            level,
            tree.root().to_owned(),
            vec![tree.src()],
        );
        let err = create(&spec, None, &Progress::new()).unwrap_err();
        assert!(matches!(err, ArchiveError::InvalidLevel { .. }), "{err:?}");
        assert!(!err.to_string().is_empty());
        assert!(!spec.output.exists());
    }
}

#[test]
fn cancel_before_start_leaves_nothing() {
    let tree = Tree::new();
    for format in Format::ALL {
        let spec = spec(
            &tree,
            format,
            format.default_level(),
            tree.root().to_owned(),
            vec![tree.src()],
        );
        let progress = Progress::new();
        progress.cancel();
        let err = create(&spec, None, &progress).unwrap_err();
        assert!(matches!(err, ArchiveError::Cancelled), "{format}: {err:?}");
        assert!(!spec.output.exists(), "{format}");
        assert_no_part_files(&tree.out_dir());
    }
}

#[test]
fn cancel_during_scan() {
    let tree = Tree::new();
    let progress = Arc::new(Progress::new());
    let p = Arc::clone(&progress);
    let filter: Box<Filter> = Box::new(move |path: &Path, _: &fs::Metadata| {
        if path.ends_with("medium.txt") {
            p.cancel();
        }
        true
    });
    let spec = spec(
        &tree,
        Format::Zip,
        6,
        tree.root().to_owned(),
        vec![tree.src()],
    );
    let err = create(&spec, Some(filter.as_ref()), &progress).unwrap_err();
    assert!(matches!(err, ArchiveError::Cancelled), "{err:?}");
    assert!(!spec.output.exists());
    assert_no_part_files(&tree.out_dir());
}

#[test]
fn cancel_during_write_deletes_partial_output() {
    let tree = Tree::new();
    // 24 MiB of hardly compressible data keeps every format busy for a while.
    let mut data = Vec::with_capacity(24 << 20);
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    while data.len() < 24 << 20 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        data.extend_from_slice(&x.to_le_bytes());
    }
    let huge = tree.src().join("huge.bin");
    fs::write(&huge, &data).unwrap();
    drop(data);

    let mut cases: Vec<(Format, u32)> = Format::ALL
        .iter()
        .map(|f| (*f, *f.level_range().end()))
        .collect();
    // Level 3 compresses the 24 MiB with two LZMA2 threads.
    cases.push((Format::SevenZ, 3));
    for (format, level) in cases {
        let spec = spec(&tree, format, level, tree.src(), vec![huge.clone()]);
        let progress = Arc::new(Progress::new());
        let watcher = {
            let progress = Arc::clone(&progress);
            thread::spawn(move || {
                while progress.bytes_done() == 0 && progress.phase() != Phase::Finished {
                    thread::sleep(Duration::from_millis(1));
                }
                progress.cancel();
                std::time::Instant::now()
            })
        };
        let result = create(&spec, None, &progress);
        let cancelled_at = watcher.join().unwrap();
        eprintln!(
            "{format} level {level}: stopped {:?} after cancel",
            cancelled_at.elapsed()
        );
        assert!(
            matches!(result, Err(ArchiveError::Cancelled)),
            "{format}: {result:?}"
        );
        assert!(!spec.output.exists(), "{format}");
        assert_no_part_files(&tree.out_dir());
    }
}

/// Large enough for several LZMA2 chunks, so 7z compresses it with multiple threads.
/// Paused from the start, nothing is read or written; resumed, the archive
/// comes whole – in every format.
#[test]
fn paused_waits_and_resumed_finishes() {
    let tree = Tree::new();
    for format in Format::ALL {
        let spec = spec(&tree, format, format.default_level(), tree.root().to_owned(), vec![tree.src()]);
        let progress = Arc::new(Progress::new());
        progress.pause();
        let worker = {
            let (spec, progress) = (spec.clone(), Arc::clone(&progress));
            thread::spawn(move || create(&spec, None, &progress))
        };
        thread::sleep(Duration::from_millis(200));
        assert!(!worker.is_finished(), "{format}: waits");
        assert_eq!((progress.total_files(), progress.files_done()), (0, 0), "{format}: nothing read yet");
        progress.resume();
        let summary = worker.join().unwrap().unwrap();
        assert_eq!(summary.files, progress.total_files(), "{format}");
        assert!(spec.output.exists(), "{format}");
    }
}

/// Paused while writing, the archive does not grow; cancelled then, the
/// part written goes – in every format, 7z with several threads too.
#[test]
fn paused_while_writing_then_cancelled() {
    // zstd takes up to some 24 MiB ahead of its work, at once (a 4 MiB job
    // for each of up to four workers and the next ones waiting): it gets far
    // more, so that paused as the first bytes arrive it cannot have taken it
    // all, however late the pause comes. 7z takes more threads the larger
    // the file, so it and the others keep the smaller one.
    const SMALL: u64 = 16 << 20;
    const LARGE: u64 = 64 << 20;
    let tree = Tree::new();
    let (small, large) = (tree.src().join("small.bin"), tree.src().join("large.bin"));
    let (mut small_file, mut large_file) = (File::create(&small).unwrap(), File::create(&large).unwrap());
    let mut chunk = Vec::with_capacity(1 << 20);
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for i in 0..LARGE >> 20 {
        chunk.clear();
        while chunk.len() < 1 << 20 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            chunk.extend_from_slice(&x.to_le_bytes());
        }
        if i < SMALL >> 20 {
            small_file.write_all(&chunk).unwrap();
        }
        large_file.write_all(&chunk).unwrap();
    }
    drop((small_file, large_file));
    let mut cases: Vec<(Format, u32)> = Format::ALL.iter().map(|f| (*f, *f.level_range().end())).collect();
    cases.push((Format::SevenZ, 3));
    for (format, level) in cases {
        let (source, size) = if format == Format::TarZst { (&large, LARGE) } else { (&small, SMALL) };
        let spec = spec(&tree, format, level, tree.src(), vec![source.clone()]);
        // A compressor may take all of the file before the pause arrives (7z
        // takes a chunk for each thread at once, all of the smaller file), on
        // a busy machine above all. Then nothing is left to hold back, and it
        // is tried again.
        for attempt in 1.. {
            let progress = Arc::new(Progress::new());
            let worker = {
                let (spec, progress) = (spec.clone(), Arc::clone(&progress));
                thread::spawn(move || create(&spec, None, &progress))
            };
            while progress.bytes_done() == 0 && !worker.is_finished() {
                thread::sleep(Duration::from_millis(1));
            }
            progress.pause();
            // What was on its way when it paused arrives, then the work waits
            // at its next check – however long that takes on a busy machine.
            let deadline = Instant::now() + Duration::from_secs(60);
            while !progress.is_held() && !worker.is_finished() {
                assert!(Instant::now() < deadline, "{format} {level}: reaches a check");
                thread::sleep(Duration::from_millis(1));
            }
            if progress.is_held() {
                let (bytes, written) = (progress.bytes_done(), fs::metadata(&spec.output).map(|m| m.len()).ok());
                thread::sleep(Duration::from_millis(300));
                assert!(!worker.is_finished(), "{format} {level}: waits");
                assert_eq!(progress.bytes_done(), bytes, "{format} {level}: nothing read while paused");
                assert_eq!(fs::metadata(&spec.output).map(|m| m.len()).ok(), written, "{format} {level}: nothing written while paused");
                progress.cancel();
                let result = worker.join().unwrap();
                assert!(matches!(result, Err(ArchiveError::Cancelled)), "{format} {level}: {result:?}");
                assert!(!spec.output.exists(), "{format} {level}");
                assert_no_part_files(&tree.out_dir());
                if bytes < size {
                    break;
                }
            } else {
                // Finished: it had passed its last check when the pause came.
                worker.join().unwrap().unwrap();
                fs::remove_file(&spec.output).unwrap();
            }
            assert!(attempt < 5, "{format} {level}: held part way (never in {attempt} attempts)");
        }
    }
}

#[test]
fn sevenz_multithreaded_large_file() {
    let tree = Tree::new();
    // Level 1 cuts chunks of at most 2 MiB: 5 MiB are several, compressed
    // side by side (the same code at every level; higher ones are only slower).
    let mut data = Vec::with_capacity(5 << 20);
    let mut i: u64 = 0;
    while data.len() < 5 << 20 {
        data.extend_from_slice(
            format!("Zeile {i}: {}\n", i.wrapping_mul(0x9E37_79B9) % 100_003).as_bytes(),
        );
        i += 1;
    }
    let file = tree.src().join("lines.txt");
    fs::write(&file, &data).unwrap();
    let spec = spec(&tree, Format::SevenZ, 1, tree.src(), vec![file.clone()]);
    let summary = run(&spec, None);
    assert_eq!(summary.bytes_in, data.len() as u64);
    assert!(summary.bytes_out < summary.bytes_in / 2);
    let (listing, _) = read_archive(Format::SevenZ, &spec.output, "");
    assert_eq!(listing.len(), 1);
    assert!(listing["lines.txt"] == Node::File(data));
}

/// A file opened without sharing by another handle cannot be read; it is skipped.
#[cfg(windows)]
#[test]
fn locked_file_is_skipped() {
    use std::os::windows::fs::OpenOptionsExt;

    let tree = Tree::new();
    let locked = tree.src().join("nested").join("medium.txt");
    let _guard = File::options()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .unwrap();

    let mut expected = Tree::expected_with_prefix();
    expected.remove("src/nested/medium.txt");
    for format in Format::ALL {
        let spec = spec(
            &tree,
            format,
            format.default_level(),
            tree.root().to_owned(),
            vec![tree.src()],
        );
        let summary = run(&spec, None);
        assert_eq!(summary.skipped.len(), 1, "{format}: {:?}", summary.skipped);
        assert_eq!(summary.skipped[0].0, locked);
        assert_eq!(summary.files, file_count(&expected));
        let (listing, _) = read_archive(format, &spec.output, "");
        assert_eq!(listing, expected, "{format}");
    }
}

/// A file without read permission is skipped (not testable as root).
#[cfg(unix)]
#[test]
fn unreadable_file_is_skipped() {
    use std::os::unix::fs::PermissionsExt;

    let tree = Tree::new();
    let locked = tree.src().join("nested").join("medium.txt");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if File::open(&locked).is_ok() {
        return; // running as root
    }
    let mut expected = Tree::expected_with_prefix();
    expected.remove("src/nested/medium.txt");
    for format in Format::ALL {
        let spec = spec(
            &tree,
            format,
            format.default_level(),
            tree.root().to_owned(),
            vec![tree.src()],
        );
        let summary = run(&spec, None);
        assert_eq!(summary.skipped.len(), 1, "{format}: {:?}", summary.skipped);
        let (listing, _) = read_archive(format, &spec.output, "");
        assert_eq!(listing, expected, "{format}");
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
}

#[cfg(windows)]
#[test]
fn common_base_windows() {
    let p = |s: &str| PathBuf::from(s);
    assert_eq!(common_base(&[p(r"C:\a\b\file.txt")]), Some(p(r"C:\a\b")));
    assert_eq!(common_base(&[p(r"C:\a\b")]), Some(p(r"C:\a")));
    assert_eq!(
        common_base(&[p(r"C:\a\b\x.txt"), p(r"C:\a\b\y.txt")]),
        Some(p(r"C:\a\b"))
    );
    assert_eq!(
        common_base(&[p(r"C:\a\b\x"), p(r"C:\a\c\y")]),
        Some(p(r"C:\a"))
    );
    // Case-insensitive; spelled like the first path.
    assert_eq!(
        common_base(&[p(r"C:\Daten\Fotos\1.jpg"), p(r"c:\daten\FOTOS\2.jpg")]),
        Some(p(r"C:\Daten\Fotos"))
    );
    assert_eq!(
        common_base(&[p(r"C:\a\b"), p(r"c:\A\B\c\d.txt")]),
        Some(p(r"C:\a"))
    );
    assert_eq!(common_base(&[p(r"C:\x.txt")]), Some(p(r"C:\")));
    assert_eq!(common_base(&[p(r"C:\x"), p(r"D:\y")]), None);
    assert_eq!(common_base(&[p(r"C:\")]), None);
    assert_eq!(common_base(&[]), None);
}

#[cfg(unix)]
#[test]
fn common_base_unix() {
    let p = |s: &str| PathBuf::from(s);
    assert_eq!(common_base(&[p("/a/b/file.txt")]), Some(p("/a/b")));
    assert_eq!(common_base(&[p("/a/b")]), Some(p("/a")));
    assert_eq!(common_base(&[p("/a/b/x"), p("/a/c/y")]), Some(p("/a")));
    assert_eq!(common_base(&[p("/a/B/x"), p("/a/b/y")]), Some(p("/a")));
    assert_eq!(common_base(&[p("/x"), p("/y")]), Some(p("/")));
    assert_eq!(common_base(&[p("/")]), None);
    assert_eq!(common_base(&[]), None);
}

#[test]
fn common_base_of_real_tree() {
    let tree = Tree::new();
    let src = tree.src();
    assert_eq!(common_base(&[src.join("a.txt")]), Some(src.clone()));
    assert_eq!(
        common_base(&[src.join("a.txt"), src.join("nested").join("deeper")]),
        Some(src.clone())
    );
    assert_eq!(
        common_base(std::slice::from_ref(&src)),
        Some(tree.root().to_owned())
    );
}

#[test]
fn format_metadata() {
    let ext: Vec<_> = Format::ALL.iter().map(Format::extension).collect();
    assert_eq!(ext, ["zip", "7z", "tar.gz", "tar.zst"]);
    for format in Format::ALL {
        assert!(format.level_range().contains(&format.default_level()));
    }
    assert_eq!(*Format::Zip.level_range().start(), 0);
    assert_eq!(*Format::SevenZ.level_range().start(), 0);
}

/// Zip64: a file larger than 4 GiB. Needs ~4.5 GiB of free disk space and takes a while, so it
/// only runs on request: `cargo test -p platzwart-archive -- --ignored`.
#[test]
#[ignore]
fn zip64_large_file() {
    let tree = Tree::new();
    let big = tree.root().join("big.bin");
    let size = (4u64 << 30) + 12345;
    File::create(&big).unwrap().set_len(size).unwrap();
    let spec = ArchiveSpec {
        output: tree.out_dir().join("big.zip"),
        format: Format::Zip,
        level: 1,
        base: tree.root().to_owned(),
        entries: vec![big.clone(), tree.src().join("a.txt")],
    };
    let summary = run(&spec, None);
    assert_eq!(summary.files, 2);
    assert_eq!(summary.bytes_in, size + 12);
    fs::remove_file(&big).unwrap();

    let mut zip = zip::ZipArchive::new(File::open(&spec.output).unwrap()).unwrap();
    assert_eq!(zip.len(), 2);
    let mut file = zip.by_name("big.bin").unwrap();
    assert_eq!(file.size(), size);
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        assert!(buf[..n].iter().all(|&b| b == 0));
        total += n as u64;
    }
    assert_eq!(total, size);
}
