//! Copy and move with the standard library alone, for desktops without a
//! shell that does it (Linux, macOS): what Explorer's silent copy does – a
//! name taken gets a new one (`a (2).txt`), nothing is ever replaced, and
//! the first error ends the operation and is returned.
//!
//! A [`Control`] pauses and stops it between files and between blocks of
//! a large file (not on macOS, where a file is copied whole – the system's
//! copy brings along what else it has, its tags and the like); it counts
//! the bytes to copy. Stopped, the file being written goes again and what
//! is done stays.
//!
//! Compiled everywhere, so its tests run on every platform; only the Linux
//! and macOS backends use it.

#![cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use crate::{Control, FileOp, OpOutcome};

/// Whether a file of `len` bytes is copied in blocks, a stop between each:
/// from 4 MiB on – on macOS never, the system copies the file whole.
fn in_blocks(len: u64) -> bool {
    !cfg!(target_os = "macos") && len >= 4 << 20
}

/// The size of a block.
const BLOCK: usize = 1 << 20;

/// Copies or moves `sources` into `dest_dir` (made if missing), each under
/// its own name or, where that is taken, a free one.
pub(crate) fn file_operation(op: FileOp, sources: &[PathBuf], dest_dir: &Path, control: &Control) -> io::Result<OpOutcome> {
    if sources.is_empty() {
        return Ok(OpOutcome::default());
    }
    let dest_dir = std::path::absolute(dest_dir)?;
    match fs::metadata(&dest_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(io::Error::new(io::ErrorKind::NotADirectory, "the destination is not a directory")),
        Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir_all(&dest_dir)?,
        Err(err) => return Err(err),
    }
    let mut pairs = Vec::with_capacity(sources.len());
    for source in sources {
        let source = std::path::absolute(source)?;
        let name = source
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{} has no name", source.display())))?;
        let dest = dest_dir.join(name);
        pairs.push((source, dest));
    }
    run(op, &pairs, control)
}

/// Copies or moves each source to the full path paired with it, making the
/// folders on the way first.
pub(crate) fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)], control: &Control) -> io::Result<OpOutcome> {
    let pairs: Vec<(PathBuf, PathBuf)> =
        pairs.iter().map(|(source, dest)| Ok((std::path::absolute(source)?, std::path::absolute(dest)?))).collect::<io::Result<_>>()?;
    run(op, &pairs, control)
}

/// Each source to its destination: first what there is to copy counted,
/// then one by one – stopped, it is `aborted`.
fn run(op: FileOp, pairs: &[(PathBuf, PathBuf)], control: &Control) -> io::Result<OpOutcome> {
    for (source, dest) in pairs {
        if op == FileOp::Copy || !same_drive(source, dest) {
            control.add_total(size(source));
        }
    }
    for (source, dest) in pairs {
        if let Some(dir) = dest.parent() {
            fs::create_dir_all(dir)?;
        }
        let moved = if control.stop_here() { Err(stopped()) } else { transfer(op, source, dest, &rename, control) };
        match moved {
            Ok(()) => {}
            Err(_) if control.is_cancelled() => return Ok(OpOutcome { aborted: true }),
            Err(err) => return Err(err),
        }
    }
    Ok(OpOutcome::default())
}

/// The error a stop ends the work with (`run` makes it `aborted`).
fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "stopped")
}

/// Renaming that never replaces anything ([`crate::rename_no_replace`]).
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    crate::sys::rename_no_replace(from, to)
}

/// Whether a move from `source` to `dest` is a rename – both on one drive
/// (on Windows, where this runs in tests only, taken as so).
fn same_drive(source: &Path, dest: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let dest_dir = dest.ancestors().skip(1).find(|dir| dir.exists());
        if let (Ok(a), Some(Ok(b))) = (fs::symlink_metadata(source), dest_dir.map(fs::metadata)) {
            return a.dev() == b.dev();
        }
    }
    let _ = (source, dest);
    true
}

/// The bytes of the files in `path`, links not followed.
fn size(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::read_dir(path).map_or(0, |entries| entries.flatten().map(|entry| size(&entry.path())).sum()),
        Ok(meta) if meta.is_file() => meta.len(),
        _ => 0,
    }
}

/// One entry to `wanted` – or, where that is taken, to a free name beside
/// it. `rename` is how a move tries first (one step on the same drive).
fn transfer(op: FileOp, source: &Path, wanted: &Path, rename: &dyn Fn(&Path, &Path) -> io::Result<()>, control: &Control) -> io::Result<()> {
    let kind = fs::symlink_metadata(source)?.file_type();
    if kind.is_dir() && wanted.starts_with(source) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} cannot go into itself", source.display()),
        ));
    }
    if op == FileOp::Move && same_entry(source, wanted) {
        // Where it is already: nothing to do.
        return Ok(());
    }
    let target = free_name(wanted);
    match op {
        FileOp::Copy => copy_new(source, &target, control),
        FileOp::Move => match rename(source, &target) {
            Ok(()) => Ok(()),
            // Another drive: copied, then the original removed.
            Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
                if let Err(err) = copy_new(source, &target, control) {
                    // What was made here is ours alone (the name was free):
                    // the original stays whole.
                    let _ = remove(&target);
                    return Err(err);
                }
                remove(source)
            }
            Err(err) => Err(err),
        },
    }
}

/// `path` itself where nothing is there, else the first free one of
/// `name (2).ext`, `name (3).ext` …
pub(crate) fn free_name(path: &Path) -> PathBuf {
    if fs::symlink_metadata(path).is_err() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|candidate| fs::symlink_metadata(candidate).is_err())
        .expect("some number is free")
}

/// Whether both name the same entry (also in another case, where the file
/// system does not tell case apart).
fn same_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let (Ok(a), Ok(b)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
            return (a.dev(), a.ino()) == (b.dev(), b.ino());
        }
    }
    a == b
}

/// Copies `source` – a file, a link (as a link, never followed) or a folder
/// with everything in it – to `target`, where nothing is yet. Contents,
/// permissions and the time last changed come along. A stop before each
/// entry.
fn copy_new(source: &Path, target: &Path, control: &Control) -> io::Result<()> {
    if control.stop_here() {
        return Err(stopped());
    }
    let meta = fs::symlink_metadata(source)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        copy_link(source, target)
    } else if kind.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_new(&entry.path(), &target.join(entry.file_name()), control)?;
        }
        let _ = fs::set_permissions(target, meta.permissions());
        keep_time(target, &meta);
        Ok(())
    } else {
        // Never over something there: made new, then filled – and what
        // did not get filled goes again (it is ours alone).
        let file = fs::OpenOptions::new().write(true).create_new(true).open(target)?;
        let filled = if !in_blocks(meta.len()) {
            drop(file);
            fs::copy(source, target).map(|_| control.add_done(meta.len()))
        } else {
            copy_in_blocks(source, file, &meta, control)
        };
        if let Err(err) = filled {
            let _ = fs::remove_file(target);
            return Err(err);
        }
        keep_time(target, &meta);
        Ok(())
    }
}

/// The contents of `source` into `target` (new and empty), a block at a
/// time with a stop before each; then its permissions.
fn copy_in_blocks(source: &Path, mut target: fs::File, meta: &fs::Metadata, control: &Control) -> io::Result<()> {
    let mut from = fs::File::open(source)?;
    // In the kernel where it can (no detour through here; on a network
    // drive the server may copy by itself) – else read and written here.
    #[cfg(target_os = "linux")]
    let mut in_kernel = true;
    let mut buffer = vec![0u8; BLOCK];
    loop {
        if control.stop_here() {
            return Err(stopped());
        }
        #[cfg(target_os = "linux")]
        if in_kernel {
            match copy_range(&from, &target, BLOCK) {
                Ok(0) => break,
                Ok(n) => {
                    control.add_done(n as u64);
                    continue;
                }
                // Not here (another file system, an old kernel): the way
                // below, from where both files are.
                Err(err) if matches!(err.raw_os_error(), Some(libc::EXDEV | libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL | libc::EPERM)) => {
                    in_kernel = false;
                }
                Err(err) => return Err(err),
            }
        }
        let n = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        target.write_all(&buffer[..n])?;
        control.add_done(n as u64);
    }
    target.flush()?;
    target.set_permissions(meta.permissions())
}

/// Up to `len` bytes from where `from` is to where `to` is, both moved on
/// (`copy_file_range`); 0 at the end.
#[cfg(target_os = "linux")]
fn copy_range(from: &fs::File, to: &fs::File, len: usize) -> io::Result<usize> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: two open files; null offsets: the files' own positions are used and moved on.
    let n = unsafe { libc::copy_file_range(from.as_raw_fd(), std::ptr::null_mut(), to.as_raw_fd(), std::ptr::null_mut(), len, 0) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

#[cfg(unix)]
fn copy_link(source: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(source)?, target)
}

#[cfg(windows)]
fn copy_link(source: &Path, target: &Path) -> io::Result<()> {
    let to = fs::read_link(source)?;
    if fs::metadata(source).is_ok_and(|m| m.is_dir()) {
        std::os::windows::fs::symlink_dir(to, target)
    } else {
        std::os::windows::fs::symlink_file(to, target)
    }
}

/// The copy keeps the time the original was last changed (where the file
/// system lets it; a folder on Windows does not open as a file).
fn keep_time(target: &Path, meta: &fs::Metadata) {
    if let (Ok(modified), Ok(file)) = (meta.modified(), fs::File::options().write(!meta.is_dir()).read(meta.is_dir()).open(target)) {
        let _ = file.set_modified(modified);
    }
}

/// Removes a file, a link or a folder with everything in it.
fn remove(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// The work without anything steering it.
    fn file_operation(op: FileOp, sources: &[PathBuf], dest_dir: &Path) -> io::Result<OpOutcome> {
        super::file_operation(op, sources, dest_dir, &Control::new())
    }

    fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)]) -> io::Result<OpOutcome> {
        super::file_operation_each(op, pairs, &Control::new())
    }

    fn transfer(op: FileOp, source: &Path, wanted: &Path, rename: &dyn Fn(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
        super::transfer(op, source, wanted, rename, &Control::new())
    }

    /// Runs `work` on a thread; returns once it waits, paused by itself
    /// after `stops` stops.
    fn paused_after<T: Send + 'static>(stops: u64, work: impl FnOnce(&Control) -> T + Send + 'static) -> (Arc<Control>, std::thread::JoinHandle<T>) {
        let control = Arc::new(Control::new());
        control.pause_after(stops);
        let worker = std::thread::spawn({
            let control = control.clone();
            move || work(&control)
        });
        let until = Instant::now() + Duration::from_secs(20);
        while !control.is_paused() && !worker.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(control.is_paused(), "paused by itself");
        // It waits there now; a moment for anything it would wrongly do.
        std::thread::sleep(Duration::from_millis(100));
        (control, worker)
    }

    /// Paused between two files, nothing goes on; stopped, what was copied
    /// stays and the rest never comes – resumed instead, all comes.
    #[test]
    fn paused_and_stopped_between_files() {
        let dir = temp("stop-between");
        fs::write(dir.join("a.txt"), "aaa").unwrap();
        fs::write(dir.join("b.txt"), "bb").unwrap();
        let sources = vec![dir.join("a.txt"), dir.join("b.txt")];
        // Two stops for a.txt (before it, before its contents), then b.txt.
        let work = |dest: PathBuf, sources: Vec<PathBuf>| move |control: &Control| super::file_operation(FileOp::Copy, &sources, &dest, control);
        let (control, worker) = paused_after(2, work(dir.join("ziel"), sources.clone()));
        assert_eq!(read(&dir.join("ziel/a.txt")), "aaa");
        assert!(!dir.join("ziel/b.txt").exists(), "waits before b.txt");
        assert_eq!(control.progress(), (3, 5), "the bytes of both counted first");
        control.cancel();
        assert!(worker.join().unwrap().unwrap().aborted);
        assert!(dir.join("ziel/a.txt").exists() && !dir.join("ziel/b.txt").exists());

        let (control, worker) = paused_after(2, work(dir.join("ziel2"), sources));
        assert!(!dir.join("ziel2/b.txt").exists());
        control.resume();
        assert!(!worker.join().unwrap().unwrap().aborted);
        assert_eq!(read(&dir.join("ziel2/b.txt")), "bb");
        assert_eq!(control.progress(), (5, 5));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A large file is copied in blocks: paused in the middle of it, a part
    /// is there; stopped, that part goes again and what was done before
    /// stays. Resumed instead, it comes whole. (Not on macOS: a file is
    /// copied whole there.)
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn stopped_in_the_middle_of_a_large_file() {
        let dir = temp("stop-large");
        fs::write(dir.join("a.txt"), "aaa").unwrap();
        let contents: Vec<u8> = (0..10 * BLOCK as u32).map(|i| (i % 251) as u8).collect();
        fs::write(dir.join("gross.bin"), &contents).unwrap();
        let sources = vec![dir.join("a.txt"), dir.join("gross.bin")];
        let work = |dest: PathBuf, sources: Vec<PathBuf>| move |control: &Control| super::file_operation(FileOp::Copy, &sources, &dest, control);
        // a.txt: two stops; gross.bin: two, then one before each block –
        // two blocks pass.
        let (control, worker) = paused_after(6, work(dir.join("ziel"), sources.clone()));
        let part = fs::metadata(dir.join("ziel/gross.bin")).unwrap().len();
        assert!(part > 0 && part < contents.len() as u64, "a part is there: {part}");
        assert_eq!(control.progress().0, 3 + part);
        control.cancel();
        assert!(worker.join().unwrap().unwrap().aborted);
        assert!(!dir.join("ziel/gross.bin").exists(), "the half file goes");
        assert_eq!(read(&dir.join("ziel/a.txt")), "aaa", "what was done stays");

        let (control, worker) = paused_after(6, work(dir.join("ziel2"), sources));
        control.resume();
        assert!(!worker.join().unwrap().unwrap().aborted);
        assert!(fs::read(dir.join("ziel2/gross.bin")).unwrap() == contents, "whole");
        assert_eq!(control.progress(), (3 + contents.len() as u64, 3 + contents.len() as u64));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A move to another drive stopped part way: the original stays whole,
    /// nothing of it is left where it was going.
    #[test]
    fn a_move_to_another_drive_stopped() {
        let dir = temp("stop-move");
        fs::create_dir_all(dir.join("ordner")).unwrap();
        for name in ["1.txt", "2.txt", "3.txt"] {
            fs::write(dir.join("ordner").join(name), name).unwrap();
        }
        fs::create_dir_all(dir.join("ziel")).unwrap();
        let (from, to) = (dir.join("ordner"), dir.join("ziel/ordner"));
        // The folder, one file – then it waits.
        let (control, worker) = paused_after(2, move |control: &Control| {
            let elsewhere = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
            super::transfer(FileOp::Move, &from, &to, &elsewhere, control)
        });
        assert_eq!(fs::read_dir(dir.join("ziel/ordner")).unwrap().count(), 1, "one copied, then it waits");
        control.cancel();
        assert!(worker.join().unwrap().is_err());
        assert!(!dir.join("ziel/ordner").exists(), "nothing left there");
        assert_eq!(fs::read_dir(dir.join("ordner")).unwrap().count(), 3, "the original stays whole");
        fs::remove_dir_all(&dir).unwrap();
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("platzwart-copy-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// Files and folders are copied whole into the destination, which is
    /// made where missing; the originals stay, and so do the times.
    #[test]
    fn copies_files_and_folders() {
        let dir = temp("whole");
        fs::create_dir_all(dir.join("quelle/fotos/2024")).unwrap();
        fs::write(dir.join("quelle/fotos/2024/a.jpg"), "bild").unwrap();
        fs::write(dir.join("quelle/notiz.txt"), "notiz").unwrap();
        let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        fs::File::options().write(true).open(dir.join("quelle/notiz.txt")).unwrap().set_modified(past).unwrap();
        let sources = [dir.join("quelle/fotos"), dir.join("quelle/notiz.txt")];
        file_operation(FileOp::Copy, &sources, &dir.join("ziel/neu")).unwrap();
        assert_eq!(read(&dir.join("ziel/neu/fotos/2024/a.jpg")), "bild");
        assert_eq!(read(&dir.join("ziel/neu/notiz.txt")), "notiz");
        assert_eq!(fs::metadata(dir.join("ziel/neu/notiz.txt")).unwrap().modified().unwrap(), past);
        assert!(dir.join("quelle/fotos/2024/a.jpg").exists() && dir.join("quelle/notiz.txt").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A name taken gets a free one – what was there stays as it was, also
    /// a folder of that name (nothing is merged into it).
    #[test]
    fn never_replaces_what_is_there() {
        let dir = temp("taken");
        fs::create_dir_all(dir.join("ziel/fotos")).unwrap();
        fs::write(dir.join("ziel/fotos/alt.jpg"), "alt").unwrap();
        fs::write(dir.join("ziel/a.txt"), "alt").unwrap();
        fs::write(dir.join("ziel/a (2).txt"), "auch alt").unwrap();
        fs::create_dir_all(dir.join("fotos")).unwrap();
        fs::write(dir.join("fotos/neu.jpg"), "neu").unwrap();
        fs::write(dir.join("a.txt"), "neu").unwrap();
        file_operation(FileOp::Copy, &[dir.join("a.txt"), dir.join("fotos")], &dir.join("ziel")).unwrap();
        assert_eq!(read(&dir.join("ziel/a.txt")), "alt");
        assert_eq!(read(&dir.join("ziel/a (2).txt")), "auch alt");
        assert_eq!(read(&dir.join("ziel/a (3).txt")), "neu");
        assert_eq!(fs::read_dir(dir.join("ziel/fotos")).unwrap().count(), 1, "nothing merged in");
        assert_eq!(read(&dir.join("ziel/fotos (2)/neu.jpg")), "neu");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Copied into its own folder, a file becomes its copy beside itself.
    #[test]
    fn a_copy_beside_itself() {
        let dir = temp("beside");
        fs::write(dir.join("bericht.tar.gz"), "x").unwrap();
        file_operation(FileOp::Copy, &[dir.join("bericht.tar.gz")], &dir).unwrap();
        file_operation(FileOp::Copy, &[dir.join("bericht.tar.gz")], &dir).unwrap();
        let mut names: Vec<String> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["bericht.tar (2).gz", "bericht.tar (3).gz", "bericht.tar.gz"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A move leaves nothing behind; one into the folder it is in already
    /// changes nothing.
    #[test]
    fn moves() {
        let dir = temp("move");
        fs::create_dir_all(dir.join("ordner/innen")).unwrap();
        fs::write(dir.join("ordner/innen/x.txt"), "x").unwrap();
        fs::write(dir.join("y.txt"), "y").unwrap();
        file_operation(FileOp::Move, &[dir.join("ordner"), dir.join("y.txt")], &dir.join("ziel")).unwrap();
        assert_eq!(read(&dir.join("ziel/ordner/innen/x.txt")), "x");
        assert_eq!(read(&dir.join("ziel/y.txt")), "y");
        assert!(!dir.join("ordner").exists() && !dir.join("y.txt").exists());
        file_operation(FileOp::Move, &[dir.join("ziel/y.txt")], &dir.join("ziel")).unwrap();
        assert_eq!(fs::read_dir(dir.join("ziel")).unwrap().count(), 2, "no y (2).txt");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A folder never goes into itself: refused, nothing made.
    #[test]
    fn not_into_itself() {
        let dir = temp("itself");
        fs::create_dir_all(dir.join("a/b")).unwrap();
        for op in [FileOp::Copy, FileOp::Move] {
            let err = file_operation(op, &[dir.join("a")], &dir.join("a/b")).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
        assert_eq!(fs::read_dir(dir.join("a/b")).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// To another drive a move is a copy and the original removed; if the
    /// copy fails, the original stays and no half copy is left.
    #[test]
    fn a_move_to_another_drive() {
        let dir = temp("drive");
        fs::create_dir_all(dir.join("ordner/innen")).unwrap();
        fs::write(dir.join("ordner/innen/x.txt"), "x").unwrap();
        fs::create_dir_all(dir.join("ziel")).unwrap();
        let elsewhere = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        transfer(FileOp::Move, &dir.join("ordner"), &dir.join("ziel/ordner"), &elsewhere).unwrap();
        assert_eq!(read(&dir.join("ziel/ordner/innen/x.txt")), "x");
        assert!(!dir.join("ordner").exists());

        // A file that cannot be read: the copy fails part way.
        fs::create_dir_all(dir.join("zwei/a")).unwrap();
        fs::write(dir.join("zwei/a/gut.txt"), "gut").unwrap();
        fs::create_dir_all(dir.join("zwei/b")).unwrap();
        let unreadable = dir.join("zwei/b/kein-zugriff.txt");
        let blocked = block_reading(&unreadable);
        if blocked {
            let err = transfer(FileOp::Move, &dir.join("zwei"), &dir.join("ziel/zwei"), &elsewhere);
            unblock_reading(&unreadable);
            assert!(err.is_err());
            assert!(dir.join("zwei/a/gut.txt").exists(), "the original stays");
            assert!(!dir.join("ziel/zwei").exists(), "no half copy");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Makes a file at `path` that cannot be opened for reading (false
    /// where that cannot be done, as for root).
    #[cfg(unix)]
    fn block_reading(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt as _;
        fs::write(path, "geheim").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        fs::File::open(path).is_err()
    }

    #[cfg(unix)]
    fn unblock_reading(path: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    /// Not here: that needs access lists (the half-copy case is checked on
    /// Linux and macOS, where this code runs).
    #[cfg(not(unix))]
    fn block_reading(_: &Path) -> bool {
        false
    }

    #[cfg(not(unix))]
    fn unblock_reading(_: &Path) {}

    /// Links are copied as links, never followed.
    #[cfg(unix)]
    #[test]
    fn links_stay_links() {
        let dir = temp("links");
        fs::create_dir_all(dir.join("quelle")).unwrap();
        std::os::unix::fs::symlink("/gibt/es/nicht", dir.join("quelle/link")).unwrap();
        file_operation(FileOp::Copy, &[dir.join("quelle")], &dir.join("ziel")).unwrap();
        assert_eq!(fs::read_link(dir.join("ziel/quelle/link")).unwrap(), Path::new("/gibt/es/nicht"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Each pair goes to its own path; the folders on the way are made.
    #[test]
    fn each_to_its_own_place() {
        let dir = temp("each");
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join("b.txt"), "b").unwrap();
        let pairs = [(dir.join("a.txt"), dir.join("ziel/x/a.txt")), (dir.join("b.txt"), dir.join("ziel/y/z/umbenannt.txt"))];
        file_operation_each(FileOp::Move, &pairs).unwrap();
        assert_eq!(read(&dir.join("ziel/x/a.txt")), "a");
        assert_eq!(read(&dir.join("ziel/y/z/umbenannt.txt")), "b");
        assert!(!dir.join("a.txt").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A destination that is a file is refused; nothing is empty work.
    #[test]
    fn destination_checks() {
        let dir = temp("dest");
        fs::write(dir.join("datei"), "x").unwrap();
        let err = file_operation(FileOp::Copy, &[dir.join("datei")], &dir.join("datei")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotADirectory);
        file_operation(FileOp::Copy, &[], &dir.join("nicht/gemacht")).unwrap();
        assert!(!dir.join("nicht").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
