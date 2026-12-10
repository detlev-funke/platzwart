//! Copy and move with the standard library alone, for desktops without a
//! shell that does it (Linux, macOS): what Explorer's silent copy does – a
//! name taken gets a new one (`a (2).txt`), nothing is ever replaced, and
//! the first error ends the operation and is returned.
//!
//! Compiled everywhere, so its tests run on every platform; only the Linux
//! and macOS backends use it.

#![cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::{FileOp, OpOutcome};

/// Copies or moves `sources` into `dest_dir` (made if missing), each under
/// its own name or, where that is taken, a free one.
pub(crate) fn file_operation(op: FileOp, sources: &[PathBuf], dest_dir: &Path) -> io::Result<OpOutcome> {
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
    for source in sources {
        let source = std::path::absolute(source)?;
        let name = source
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{} has no name", source.display())))?;
        transfer(op, &source, &dest_dir.join(name), &rename)?;
    }
    Ok(OpOutcome::default())
}

/// Copies or moves each source to the full path paired with it, making the
/// folders on the way first.
pub(crate) fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)]) -> io::Result<OpOutcome> {
    for (source, dest) in pairs {
        let (source, dest) = (std::path::absolute(source)?, std::path::absolute(dest)?);
        if let Some(dir) = dest.parent() {
            fs::create_dir_all(dir)?;
        }
        transfer(op, &source, &dest, &rename)?;
    }
    Ok(OpOutcome::default())
}

/// Renaming that never replaces anything ([`crate::rename_no_replace`]).
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    crate::sys::rename_no_replace(from, to)
}

/// One entry to `wanted` – or, where that is taken, to a free name beside
/// it. `rename` is how a move tries first (one step on the same drive).
fn transfer(op: FileOp, source: &Path, wanted: &Path, rename: &dyn Fn(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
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
        FileOp::Copy => copy_new(source, &target),
        FileOp::Move => match rename(source, &target) {
            Ok(()) => Ok(()),
            // Another drive: copied, then the original removed.
            Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
                if let Err(err) = copy_new(source, &target) {
                    // What was made here is ours alone (the name was free).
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
/// permissions and the time last changed come along.
fn copy_new(source: &Path, target: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(source)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        copy_link(source, target)
    } else if kind.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_new(&entry.path(), &target.join(entry.file_name()))?;
        }
        let _ = fs::set_permissions(target, meta.permissions());
        keep_time(target, &meta);
        Ok(())
    } else {
        // Never over something there: made new, then filled.
        fs::OpenOptions::new().write(true).create_new(true).open(target)?;
        fs::copy(source, target)?;
        keep_time(target, &meta);
        Ok(())
    }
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
