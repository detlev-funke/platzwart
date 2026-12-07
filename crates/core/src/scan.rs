//! Streaming, parallel directory scan.
//!
//! [`start`] returns at once with an [`FsTree`] that holds only the roots and
//! a [`Scanner`] working on a background thread. Each directory is read on a
//! rayon worker and reported as one [`Listing`] before its subdirectories fan
//! out to further workers. The owner of the tree pulls listings with
//! [`Scanner::drain_into`] whenever it likes (a UI: a few times per second),
//! so partial results are visible right away.
//!
//! Symbolic links and junctions are recorded but never followed.

use std::fmt;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::tree::{DirToken, FsTree, NodeKind, name_key};

/// What to scan, and how to show it at the top of the tree.
#[derive(Clone, Debug)]
pub struct ScanRoot {
    /// The folder or drive to scan.
    pub path: PathBuf,
    /// What the tree shows for it at the top (a drive's label, say).
    pub label: String,
}

/// A top-level folder read only when it is opened (see [`list_on_demand`]):
/// a network drive, or the network.
#[derive(Clone, Debug)]
pub struct OnDemandRoot {
    /// The drive or the network's folder.
    pub path: PathBuf,
    /// What the tree shows for it at the top.
    pub label: String,
    /// Its folders are read one level at a time, each when it is opened
    /// (the network); else the whole folder when it is opened.
    pub shallow: bool,
}

/// The entries of one directory, as sent from the scanner to the tree.
#[derive(Debug)]
pub struct Listing {
    /// Which directory this lists (see [`Entry::subdir`]).
    pub token: DirToken,
    /// Its own entries: files, folders and links.
    pub entries: Vec<Entry>,
    /// Entries (or the directory itself) that could not be read.
    pub errors: u32,
    /// The directory listed again, its own entries only (see [`relist`]).
    pub relist: bool,
}

/// One entry of a [`Listing`].
#[derive(Debug)]
pub struct Entry {
    /// The name, without the path.
    pub name: String,
    /// File, folder or link.
    pub kind: NodeKind,
    /// Size in bytes; 0 for folders, links and files that could not be read.
    pub size: u64,
    /// Seconds since 1970 (UTC); 0 if unknown.
    pub modified: i64,
    /// When it was created, seconds since 1970 (UTC); 0 if unknown.
    pub created: i64,
    /// Token of a subdirectory, which will get its own listing.
    pub subdir: Option<DirToken>,
}

/// Counters of what the workers have read so far, plus the cancel flag.
#[derive(Debug, Default)]
pub struct Progress {
    /// Files read so far.
    pub files: AtomicU64,
    /// Directories read so far.
    pub dirs: AtomicU64,
    /// Bytes in the files read so far.
    pub bytes: AtomicU64,
    /// Entries (or directories) that could not be read so far.
    pub errors: AtomicU64,
    cancelled: AtomicBool,
}

impl Progress {
    /// Tell the workers to stop; directories not read yet are skipped.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Whether [`Progress::cancel`] was called.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    #[allow(missing_docs)]
    pub fn files(&self) -> u64 {
        self.files.load(Ordering::Relaxed)
    }

    #[allow(missing_docs)]
    pub fn dirs(&self) -> u64 {
        self.dirs.load(Ordering::Relaxed)
    }

    #[allow(missing_docs)]
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    #[allow(missing_docs)]
    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

/// Handle to a running scan. Dropping it cancels the scan.
pub struct Scanner {
    progress: Arc<Progress>,
    listings: Receiver<Listing>,
    started: Instant,
    finished: Option<Duration>,
}

impl Scanner {
    /// What the workers have read so far.
    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// Stop the scan; directories not read yet are skipped.
    pub fn cancel(&self) {
        self.progress.cancel();
    }

    /// Time since start, or the total time once everything is applied.
    pub fn elapsed(&self) -> Duration {
        self.finished.unwrap_or_else(|| self.started.elapsed())
    }

    /// Apply waiting listings to `tree` until none are left or `budget` is
    /// used up. Returns true once the workers are done and every listing has
    /// been applied.
    pub fn drain_into(&mut self, tree: &mut FsTree, budget: Duration) -> bool {
        if self.finished.is_some() {
            return true;
        }
        let deadline = Instant::now() + budget;
        let mut applied = 0u32;
        loop {
            match self.listings.try_recv() {
                Ok(listing) => tree.apply(listing),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.finished = Some(self.started.elapsed());
                    return true;
                }
            }
            applied += 1;
            if applied.is_multiple_of(64) && Instant::now() >= deadline {
                return false;
            }
        }
    }

    /// Block until the scan is done and everything is applied.
    pub fn finish_into(&mut self, tree: &mut FsTree) {
        while let Ok(listing) = self.listings.recv() {
            tree.apply(listing);
        }
        self.finished.get_or_insert_with(|| self.started.elapsed());
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        self.progress.cancel();
    }
}

/// Start scanning `roots` in the background. Directories in `excluded` are
/// skipped entirely (used to keep other mounts out of a scan of `/`).
pub fn start(roots: Vec<ScanRoot>, excluded: Vec<PathBuf>) -> (FsTree, Scanner) {
    start_with(roots, Vec::new(), excluded)
}

/// Like [`start`], with folders after the roots that are read only when
/// opened (see [`list_on_demand`]).
pub fn start_with(roots: Vec<ScanRoot>, on_demand: Vec<OnDemandRoot>, excluded: Vec<PathBuf>) -> (FsTree, Scanner) {
    let mut tree = FsTree::with_on_demand(
        roots.iter().map(|r| (r.path.as_path(), r.label.as_str())),
        on_demand.iter().map(|r| (r.path.as_path(), r.label.as_str(), r.shallow)),
    );
    tree.set_excluded(excluded);
    let jobs = roots.into_iter().enumerate().map(|(i, r)| Job { path: r.path, token: i as DirToken, known: None, shallow: false }).collect();
    let scanner = spawn(jobs, &tree);
    (tree, scanner)
}

/// Reads the given folders of `tree` that are read only when opened (see
/// [`FsTree::list_on_demand`]): whole, or in the network only their own
/// entries (their subfolders then wait to be opened in turn). Folders read
/// already or being read are skipped. `None` if nothing to do.
pub fn list_on_demand(tree: &mut FsTree, dirs: &[crate::tree::NodeId]) -> Option<Scanner> {
    let jobs: Vec<_> = dirs
        .iter()
        .filter_map(|&id| {
            let (path, shallow) = (tree.path(id), tree.node(id).shallow);
            tree.list_on_demand(id).map(|token| Job { path, token, known: None, shallow })
        })
        .collect();
    (!jobs.is_empty()).then(|| spawn(jobs, tree))
}

/// Scan the given complete directories of `tree` again (after files were
/// copied, moved or changed there). Their old contents disappear from the
/// tree at once; the new listings arrive through the returned scanner.
/// Directories still being scanned are skipped. `None` if nothing to do.
pub fn rescan(tree: &mut FsTree, dirs: &[crate::tree::NodeId]) -> Option<Scanner> {
    let jobs: Vec<_> = dirs
        .iter()
        .filter_map(|&id| {
            let (path, shallow) = (tree.path(id), tree.node(id).shallow);
            tree.reset_dir(id).map(|token| Job { path, token, known: None, shallow })
        })
        .collect();
    (!jobs.is_empty()).then(|| spawn(jobs, tree))
}

/// List the given directories of `tree` again, their own entries only
/// (something changed there outside the app): what is gone goes, what is
/// new comes – new folders are scanned whole –, the rest stays as it is,
/// with everything known below it. Works while the scan below them still
/// runs and for folders of any size. Directories whose own listing has not
/// arrived yet are skipped. `None` if nothing to do.
pub fn relist(tree: &mut FsTree, dirs: &[crate::tree::NodeId]) -> Option<Scanner> {
    let jobs: Vec<_> = dirs
        .iter()
        .filter_map(|&id| {
            let known = tree.live_children(id).filter(|&c| tree.node(c).is_dir()).map(|c| name_key(tree.name(c))).collect();
            let (path, shallow) = (tree.path(id), tree.node(id).shallow);
            tree.relist_token(id).map(|token| Job { path, token, known: Some(known), shallow })
        })
        .collect();
    (!jobs.is_empty()).then(|| spawn(jobs, tree))
}

/// A directory to read: with everything below it, or – listed again – but
/// the folders `known` in it; shallow: only its own entries.
struct Job {
    path: PathBuf,
    token: DirToken,
    known: Option<HashSet<String>>,
    shallow: bool,
}

fn spawn(jobs: Vec<Job>, tree: &FsTree) -> Scanner {
    let progress = Arc::new(Progress::default());
    let (tx, rx) = mpsc::channel();
    let ctx = Context {
        tx,
        next_token: tree.token_counter(),
        progress: progress.clone(),
        excluded: tree.excluded(),
    };
    std::thread::Builder::new()
        .name("platzwart-scan".into())
        .spawn(move || {
            // One level of single folders (the network): no pool needed.
            if jobs.iter().all(|job| job.shallow) {
                for job in jobs {
                    scan_dir(&job.path, job.token, job.known.as_ref(), job.shallow, &ctx);
                }
                return;
            }
            // Directory reads mostly wait on the disk, so more threads than
            // cores keep the I/O queue full. A large stack covers deep trees,
            // because rayon may run stolen subtrees on top of a waiting one.
            let threads = std::thread::available_parallelism().map_or(8, |n| n.get() * 2);
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .stack_size(16 * 1024 * 1024)
                .thread_name(|i| format!("platzwart-scan-{i}"))
                .build()
                .expect("scan thread pool");
            pool.install(|| {
                jobs.into_par_iter().for_each(|job| scan_dir(&job.path, job.token, job.known.as_ref(), job.shallow, &ctx));
            });
            // `ctx.tx` drops here, which tells the receiver the scan is over.
        })
        .expect("scan thread");

    Scanner { progress, listings: rx, started: Instant::now(), finished: None }
}

/// Why [`scan`] could not read the folder it was given.
#[derive(Debug)]
pub enum ScanError {
    /// The path exists but is not a folder.
    NotADirectory(PathBuf),
    /// The path could not be read.
    Io(PathBuf, std::io::Error),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADirectory(path) => write!(f, "{} is not a folder", path.display()),
            Self::Io(path, err) => write!(f, "{}: {err}", path.display()),
        }
    }
}

impl std::error::Error for ScanError {}

/// Scan one folder and wait for the result. The folder is the only child of
/// the tree's virtual root.
pub fn scan(root: &Path) -> Result<FsTree, ScanError> {
    let metadata = fs::metadata(root).map_err(|e| ScanError::Io(root.to_path_buf(), e))?;
    if !metadata.is_dir() {
        return Err(ScanError::NotADirectory(root.to_path_buf()));
    }
    let label = root.display().to_string();
    let (mut tree, mut scanner) = start(vec![ScanRoot { path: root.to_path_buf(), label }], Vec::new());
    scanner.finish_into(&mut tree);
    Ok(tree)
}

struct Context {
    tx: Sender<Listing>,
    next_token: Arc<AtomicU32>,
    progress: Arc<Progress>,
    excluded: Arc<Vec<PathBuf>>,
}

/// Reads the directory `path` and every directory below it – those named in
/// `known` (a directory listed again) excepted. Shallow: only `path` itself;
/// its folders come without a listing (they are read when opened).
fn scan_dir(path: &Path, token: DirToken, known: Option<&HashSet<String>>, shallow: bool, ctx: &Context) {
    if ctx.progress.is_cancelled() {
        return;
    }
    let read_dir = match fs::read_dir(path) {
        Ok(read_dir) => read_dir,
        // Listed again: what is known stays (gone, the folder above says so).
        Err(_) if known.is_some() => return,
        Err(_) => {
            ctx.progress.errors.fetch_add(1, Ordering::Relaxed);
            ctx.tx.send(Listing { token, entries: Vec::new(), errors: 1, relist: false }).ok();
            return;
        }
    };

    let mut entries = Vec::new();
    let mut subdirs = Vec::new();
    let (mut errors, mut files, mut bytes) = (0u32, 0u64, 0u64);
    for entry in read_dir {
        let Ok(entry) = entry else {
            errors += 1;
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            errors += 1;
            continue;
        };
        // TODO: names that are not valid Unicode are stored lossily. Keep the
        // raw OsString once rename/copy operate on scan results.
        let name = entry.file_name().to_string_lossy().into_owned();
        // On Windows size and dates come with the directory listing for free;
        // elsewhere this is one lstat per entry.
        let metadata = entry.metadata();
        let modified = metadata.as_ref().ok().and_then(|m| m.modified().ok()).map_or(0, unix_seconds);
        let created = metadata.as_ref().ok().and_then(|m| m.created().ok()).map_or(0, unix_seconds);
        // On Windows `is_dir` and `is_symlink` are exclusive; junctions count
        // as symlinks, so they are never followed.
        if file_type.is_dir() {
            let child_path = entry.path();
            if ctx.excluded.contains(&child_path) {
                continue;
            }
            // Known (listed again): what lies below it is known as well.
            // Shallow: read when it is opened.
            if shallow || known.is_some_and(|known| known.contains(&name_key(&name))) {
                entries.push(Entry { name, kind: NodeKind::Dir, size: 0, modified, created, subdir: None });
                continue;
            }
            let child_token = ctx.next_token.fetch_add(1, Ordering::Relaxed);
            subdirs.push((child_path, child_token));
            let subdir = Some(child_token);
            entries.push(Entry { name, kind: NodeKind::Dir, size: 0, modified, created, subdir });
        } else if file_type.is_symlink() {
            entries.push(Entry { name, kind: NodeKind::Link, size: 0, modified, created, subdir: None });
        } else {
            let size = match &metadata {
                Ok(metadata) => metadata.len(),
                Err(_) => {
                    errors += 1;
                    0
                }
            };
            files += 1;
            bytes += size;
            entries.push(Entry { name, kind: NodeKind::File, size, modified, created, subdir: None });
        }
    }

    let p = &ctx.progress;
    p.files.fetch_add(files, Ordering::Relaxed);
    p.bytes.fetch_add(bytes, Ordering::Relaxed);
    p.dirs.fetch_add(1, Ordering::Relaxed);
    p.errors.fetch_add(u64::from(errors), Ordering::Relaxed);

    // Report before descending, so the parent is always in the tree before
    // any of its children arrive.
    if ctx.tx.send(Listing { token, entries, errors, relist: known.is_some() }).is_err() {
        return; // Nobody listens any more.
    }
    subdirs
        .into_par_iter()
        .for_each(|(path, token)| scan_dir(&path, token, None, false, ctx));
}

pub(crate) fn unix_seconds(time: std::time::SystemTime) -> i64 {
    time.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: usize) {
        fs::write(path, vec![0u8; bytes]).unwrap();
    }

    #[test]
    fn scans_sizes_and_counts() {
        let root = std::env::temp_dir().join(format!("platzwart-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("big/inner")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        write(&root.join("small.txt"), 10);
        write(&root.join("big/a.bin"), 1000);
        write(&root.join("big/inner/b.bin"), 500);

        let tree = scan(&root).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert!(tree.is_complete());
        let top = tree.node(tree.root()).first_child;
        let t = tree.node(top);
        assert_eq!((t.size, t.files, t.dirs), (1510, 3, 3));
        assert_eq!(tree.len(), 8); // virtual root + scanned folder + 6 entries

        let big = tree.find_path(&root.join("big")).unwrap();
        assert_eq!(tree.node(big).size, 1500);
        assert_eq!(tree.path(big), root.join("big"));
        assert!((tree.share_of_parent(big) - 1500.0 / 1510.0).abs() < 1e-9);
    }

    #[test]
    fn rejects_files() {
        let file = std::env::temp_dir().join(format!("platzwart-file-{}", std::process::id()));
        write(&file, 1);
        let result = scan(&file);
        fs::remove_file(&file).unwrap();
        assert!(matches!(result, Err(ScanError::NotADirectory(_))));
    }

    #[test]
    fn several_roots_and_exclusions() {
        let base = std::env::temp_dir().join(format!("platzwart-multi-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("one/skip")).unwrap();
        fs::create_dir_all(base.join("two")).unwrap();
        write(&base.join("one/a"), 7);
        write(&base.join("one/skip/huge"), 1000);
        write(&base.join("two/b"), 3);

        let roots = vec![
            ScanRoot { path: base.join("one"), label: "Eins".into() },
            ScanRoot { path: base.join("two"), label: "Zwei".into() },
        ];
        let (mut tree, mut scanner) = start(roots, vec![base.join("one/skip")]);
        scanner.finish_into(&mut tree);
        fs::remove_dir_all(&base).unwrap();

        assert!(tree.is_complete());
        assert_eq!(tree.node(0).size, 10);
        let labels: Vec<_> = tree.node(0).children().map(|id| tree.display_name(id)).collect();
        assert_eq!(labels, ["Eins", "Zwei"]);
    }

    /// Listed again, a folder gets what is new in it – a new folder read
    /// whole – and loses what is gone; known folders are not read again.
    #[test]
    fn relist_reads_only_what_is_new() {
        let root = std::env::temp_dir().join(format!("platzwart-relist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/deep")).unwrap();
        write(&root.join("a/deep/x"), 100);
        write(&root.join("keep"), 1);
        let mut tree = scan(&root).unwrap();
        let top = tree.find_path(&root).unwrap();
        let a = tree.find_path(&root.join("a")).unwrap();

        fs::remove_file(root.join("keep")).unwrap();
        fs::create_dir_all(root.join("new/inner")).unwrap();
        write(&root.join("new/inner/y"), 7);
        write(&root.join("neu.txt"), 3);
        // Below a known folder (F5 reads that).
        write(&root.join("a/deep/unseen"), 50);
        let mut scanner = relist(&mut tree, &[top]).unwrap();
        scanner.finish_into(&mut tree);
        fs::remove_dir_all(&root).unwrap();

        assert!(tree.is_complete());
        assert!(tree.find_path(&root.join("new/inner/y")).is_some(), "a new folder is read whole");
        assert!(tree.find_path(&root.join("neu.txt")).is_some());
        assert!(tree.find_path(&root.join("keep")).is_none());
        assert!(tree.find_path(&root.join("a/deep/unseen")).is_none(), "a known one is not read again");
        assert_eq!(tree.find_path(&root.join("a")), tree.moved(a));
        assert_eq!((tree.node(0).size, tree.node(0).files, tree.node(0).dirs), (110, 3, 4));
    }

    #[test]
    fn rescan_picks_up_changes() {
        let root = std::env::temp_dir().join(format!("platzwart-rescan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/deep")).unwrap();
        write(&root.join("a/one"), 100);
        write(&root.join("keep"), 1);

        let mut tree = scan(&root).unwrap();
        let a = tree.find_path(&root.join("a")).unwrap();
        assert_eq!(tree.node(0).size, 101);

        fs::remove_file(root.join("a/one")).unwrap();
        write(&root.join("a/deep/two"), 40);
        let mut scanner = rescan(&mut tree, &[a]).unwrap();
        scanner.finish_into(&mut tree);
        fs::remove_dir_all(&root).unwrap();

        assert!(tree.is_complete());
        assert_eq!((tree.node(0).size, tree.node(0).files), (41, 2));
        assert!(tree.find_path(&root.join("a/deep/two")).is_some());
        assert!(tree.find_path(&root.join("a/one")).is_none());
    }

    /// A folder read only when opened: nothing at first; opened, whole – or,
    /// shallow (the network), one level, its folders each when opened, and
    /// F5 or a change outside read that level again, still shallow.
    #[test]
    fn folders_read_when_opened() {
        let base = std::env::temp_dir().join(format!("platzwart-on-demand-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for name in ["whole", "shallow"] {
            fs::create_dir_all(base.join(name).join("a/deep")).unwrap();
            write(&base.join(name).join("top.bin"), 10);
            write(&base.join(name).join("a/one.bin"), 20);
            write(&base.join(name).join("a/deep/two.bin"), 30);
        }
        let on_demand = |name: &str, shallow| OnDemandRoot { path: base.join(name), label: name.into(), shallow };
        let (mut tree, mut scanner) = start_with(Vec::new(), vec![on_demand("whole", false), on_demand("shallow", true)], Vec::new());
        scanner.finish_into(&mut tree);
        let (whole, shallow) = (1, 2);
        assert!(tree.is_complete());
        assert_eq!(tree.live_children(whole).count() + tree.live_children(shallow).count(), 0, "nothing read yet");

        // Opened: the whole folder.
        let mut scanner = list_on_demand(&mut tree, &[whole]).expect("something to read");
        assert!(list_on_demand(&mut tree, &[whole]).is_none(), "read already");
        scanner.finish_into(&mut tree);
        assert!(tree.is_complete());
        assert_eq!((tree.node(whole).size, tree.node(whole).files), (60, 3));

        // Shallow: one level at a time.
        let mut scanner = list_on_demand(&mut tree, &[shallow]).unwrap();
        scanner.finish_into(&mut tree);
        assert!(tree.is_complete());
        assert_eq!(tree.node(shallow).size, 10);
        let a = tree.find_path(&base.join("shallow/a")).unwrap();
        assert!(tree.node(a).on_demand && tree.node(a).shallow);
        list_on_demand(&mut tree, &[a]).unwrap().finish_into(&mut tree);
        let deep = tree.find_path(&base.join("shallow/a/deep")).unwrap();
        assert!(tree.node(deep).on_demand, "the next level waits");
        assert_eq!(tree.node(shallow).size, 30);

        // Something new outside: listed again, the new folder waits as well.
        fs::create_dir_all(base.join("shallow/b/inner")).unwrap();
        relist(&mut tree, &[shallow]).unwrap().finish_into(&mut tree);
        let b = tree.find_path(&base.join("shallow/b")).unwrap();
        assert!(tree.node(b).on_demand && tree.node(b).shallow);
        assert!(tree.find_path(&base.join("shallow/a/deep")).is_some(), "what was read stays");
        // F5: read anew, still one level.
        let a = tree.find_path(&base.join("shallow/a")).unwrap();
        rescan(&mut tree, &[a]).unwrap().finish_into(&mut tree);
        fs::remove_dir_all(&base).unwrap();
        let a = tree.find_path(&base.join("shallow/a")).unwrap();
        assert!(tree.node(a).shallow && tree.is_complete());
        let deep = tree.find_path(&base.join("shallow/a/deep")).unwrap();
        assert!(tree.node(deep).on_demand);
        assert_eq!(tree.node(shallow).size, 30);
    }
}
