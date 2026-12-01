//! Parallel directory scan.
//!
//! Each directory is read on a rayon worker; its subdirectories fan out to
//! further workers. Symbolic links and junctions are recorded but never
//! followed, so loops cannot happen. The result is flattened into an
//! [`FsTree`] with every directory's children sorted by size.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use rayon::prelude::*;

use crate::tree::{FsTree, NO_NODE, NodeId, NodeKind};

/// Live counters a UI can read while a scan runs, plus a cancel flag.
#[derive(Debug, Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub bytes: AtomicU64,
    pub errors: AtomicU64,
    cancelled: AtomicBool,
}

impl Progress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn files(&self) -> u64 {
        self.files.load(Ordering::Relaxed)
    }

    pub fn dirs(&self) -> u64 {
        self.dirs.load(Ordering::Relaxed)
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub enum ScanError {
    NotADirectory(PathBuf),
    Io(PathBuf, std::io::Error),
    Cancelled,
    ThreadPool(String),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADirectory(path) => write!(f, "{} ist kein Ordner", path.display()),
            Self::Io(path, err) => write!(f, "{}: {err}", path.display()),
            Self::Cancelled => write!(f, "Scan abgebrochen"),
            Self::ThreadPool(err) => write!(f, "Thread-Pool: {err}"),
        }
    }
}

impl std::error::Error for ScanError {}

/// Scan `root` and everything below it.
///
/// Blocks until done; run it on a background thread and watch `progress`.
pub fn scan(root: &Path, progress: &Progress) -> Result<FsTree, ScanError> {
    let started = Instant::now();
    let metadata = fs::metadata(root).map_err(|e| ScanError::Io(root.to_path_buf(), e))?;
    if !metadata.is_dir() {
        return Err(ScanError::NotADirectory(root.to_path_buf()));
    }

    // Directory reads mostly wait on the disk, so more threads than cores
    // keep the I/O queue full. A large stack covers deep trees, because
    // rayon may run stolen subtrees on top of a waiting one.
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get() * 2);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .stack_size(16 * 1024 * 1024)
        .thread_name(|i| format!("platzwart-scan-{i}"))
        .build()
        .map_err(|e| ScanError::ThreadPool(e.to_string()))?;

    let root_name = root.to_string_lossy().into_owned();
    let raw = pool.install(|| scan_dir(root.to_path_buf(), root_name, progress));
    if progress.is_cancelled() {
        return Err(ScanError::Cancelled);
    }

    let mut tree = flatten(raw);
    tree.errors = progress.errors();
    tree.elapsed = started.elapsed();
    Ok(tree)
}

/// A directory as collected by the workers, before flattening.
struct RawDir {
    name: String,
    entries: Vec<RawEntry>,
    subdirs: Vec<RawDir>,
    size: u64,
    files: u64,
    dirs: u64,
    has_errors: bool,
}

struct RawEntry {
    name: String,
    kind: NodeKind,
    size: u64,
}

fn scan_dir(path: PathBuf, name: String, progress: &Progress) -> RawDir {
    let mut dir = RawDir {
        name,
        entries: Vec::new(),
        subdirs: Vec::new(),
        size: 0,
        files: 0,
        dirs: 0,
        has_errors: false,
    };
    if progress.is_cancelled() {
        return dir;
    }

    let read_dir = match fs::read_dir(&path) {
        Ok(read_dir) => read_dir,
        Err(_) => {
            dir.has_errors = true;
            progress.errors.fetch_add(1, Ordering::Relaxed);
            return dir;
        }
    };

    let mut subdir_paths = Vec::new();
    let mut local_errors = 0;
    for entry in read_dir {
        let Ok(entry) = entry else {
            local_errors += 1;
            continue;
        };
        // TODO: names that are not valid Unicode are stored lossily. Keep the
        // raw OsString once rename/copy operate on scan results.
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(file_type) = entry.file_type() else {
            local_errors += 1;
            continue;
        };
        // On Windows `is_dir` and `is_symlink` are exclusive; junctions count
        // as symlinks, so they are never followed.
        if file_type.is_dir() {
            subdir_paths.push((entry.path(), name));
        } else if file_type.is_symlink() {
            dir.entries.push(RawEntry { name, kind: NodeKind::Link, size: 0 });
        } else {
            // On Windows the size comes with the directory listing for free;
            // elsewhere this is one lstat per file.
            let size = match entry.metadata() {
                Ok(metadata) => metadata.len(),
                Err(_) => {
                    local_errors += 1;
                    0
                }
            };
            dir.size += size;
            dir.files += 1;
            dir.entries.push(RawEntry { name, kind: NodeKind::File, size });
        }
    }

    if local_errors > 0 {
        dir.has_errors = true;
        progress.errors.fetch_add(local_errors, Ordering::Relaxed);
    }
    progress.files.fetch_add(dir.files, Ordering::Relaxed);
    progress.bytes.fetch_add(dir.size, Ordering::Relaxed);
    progress.dirs.fetch_add(1, Ordering::Relaxed);

    dir.subdirs = subdir_paths
        .into_par_iter()
        .map(|(path, name)| scan_dir(path, name, progress))
        .collect();

    for sub in &dir.subdirs {
        dir.size += sub.size;
        dir.files += sub.files;
        dir.dirs += sub.dirs + 1;
        dir.has_errors |= sub.has_errors;
    }
    dir
}

enum Child {
    Dir(RawDir),
    Entry(RawEntry),
}

impl Child {
    fn size(&self) -> u64 {
        match self {
            Child::Dir(d) => d.size,
            Child::Entry(e) => e.size,
        }
    }

    fn name(&self) -> &str {
        match self {
            Child::Dir(d) => &d.name,
            Child::Entry(e) => &e.name,
        }
    }
}

/// Lay the raw tree out in the arena, breadth-first per directory so each
/// directory's children are contiguous, largest first.
fn flatten(root: RawDir) -> FsTree {
    let node_count = (root.files + root.dirs + 1) as usize;
    let mut tree = FsTree::with_capacity(node_count, node_count * 16);
    let root_id = tree.push(
        NO_NODE,
        &root.name,
        NodeKind::Dir,
        root.size,
        root.files,
        root.dirs,
        root.has_errors,
    );

    let mut pending: Vec<(RawDir, NodeId)> = vec![(root, root_id)];
    while let Some((raw, id)) = pending.pop() {
        let mut children: Vec<Child> = raw
            .subdirs
            .into_iter()
            .map(Child::Dir)
            .chain(raw.entries.into_iter().map(Child::Entry))
            .collect();
        children.sort_unstable_by(|a, b| {
            b.size()
                .cmp(&a.size())
                .then_with(|| a.name().cmp(b.name()))
        });

        let first = tree.len() as NodeId;
        let count = children.len() as u32;
        for child in children {
            match child {
                Child::Dir(dir) => {
                    let child_id = tree.push(
                        id,
                        &dir.name,
                        NodeKind::Dir,
                        dir.size,
                        dir.files,
                        dir.dirs,
                        dir.has_errors,
                    );
                    pending.push((dir, child_id));
                }
                Child::Entry(entry) => {
                    tree.push(id, &entry.name, entry.kind, entry.size, 0, 0, false);
                }
            }
        }
        tree.set_children(id, first, count);
    }
    tree
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: usize) {
        fs::write(path, vec![0u8; bytes]).unwrap();
    }

    #[test]
    fn scans_sizes_counts_and_order() {
        let root = std::env::temp_dir().join(format!("platzwart-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("big/inner")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        write(&root.join("small.txt"), 10);
        write(&root.join("big/a.bin"), 1000);
        write(&root.join("big/inner/b.bin"), 500);

        let progress = Progress::default();
        let tree = scan(&root, &progress).unwrap();
        fs::remove_dir_all(&root).unwrap();

        let r = tree.node(tree.root());
        assert_eq!(r.size, 1510);
        assert_eq!(r.files, 3);
        assert_eq!(r.dirs, 3);
        assert_eq!(tree.len(), 7);

        // Children sorted by size, largest first: big, small.txt, empty.
        let names: Vec<_> = r.children().map(|id| tree.name(id)).collect();
        assert_eq!(names, ["big", "small.txt", "empty"]);

        let big = r.first_child;
        assert_eq!(tree.node(big).size, 1500);
        assert_eq!(tree.path(big), root.join("big"));
        assert!((tree.share_of_parent(big) - 1500.0 / 1510.0).abs() < 1e-9);
        assert_eq!(progress.files(), 3);
    }

    #[test]
    fn rejects_files() {
        let file = std::env::temp_dir().join(format!("platzwart-file-{}", std::process::id()));
        write(&file, 1);
        let result = scan(&file, &Progress::default());
        fs::remove_file(&file).unwrap();
        assert!(matches!(result, Err(ScanError::NotADirectory(_))));
    }
}
