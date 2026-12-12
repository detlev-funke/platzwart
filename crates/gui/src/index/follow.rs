//! Following what other programs change on disk, for every window at
//! once: whole drives where the system can report everything on them
//! (Windows: internal disks, macOS: all – see `browse::watch_whole`), and
//! everywhere the folders the windows show.
//!
//! A changed file gets its new size, what was deleted goes, what was
//! renamed in its folder takes the new name (keeping everything below
//! it); a folder where something came is listed again – its own entries
//! only, new folders whole – once it calmed down. So what other programs
//! make anywhere on a watched drive can be found, and nothing is read
//! anew. What happened in a folder shown comes at once; elsewhere it is
//! taken in every few seconds, so the windows do not redraw all the time
//! for what goes on somewhere on the drive.
//!
//! Where a drive is not watched whole (Linux: inotify would need a watch
//! for every single folder; Windows: USB drives and memory cards), a folder
//! opened is compared with the disk in the background, with everything
//! below it – a folder's time changes when entries come or go – and those
//! that changed are listed again. Nothing runs in the background until a
//! folder is opened there. When the system lost changes (too many at
//! once), everything followed is compared the same way.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use platzwart_core::watch::{Change, Tap, Watcher};
use platzwart_core::{DirState, FsTree, LensId, NodeId, SharedFsTree};

/// Changes taken per tick; more wait for the next one.
const CHANGES_PER_TICK: usize = 5_000;
/// What happened outside the folders shown is put into the tree this
/// often.
const FLUSH: Duration = Duration::from_secs(2);
/// A folder where something came is listed again once nothing happened
/// there for this long …
const CALM: Duration = Duration::from_millis(500);
/// … or once it has waited this long (a folder that never rests).
const AT_LATEST: Duration = Duration::from_secs(3);
/// A folder whose listing is still to come (the scan has not got there,
/// or was cancelled) is waited for this long at most.
const GIVE_UP: Duration = Duration::from_secs(300);
/// Folders handed over per tick to be compared with the disk.
const SWEEP_PER_TICK: usize = 5_000;

/// A file that changed, as it is now: size, size on disk, compressed, last
/// change.
type FileNow = (u64, u64, bool, i64);

pub struct Follow {
    watcher: Watcher,
    /// Drives watched with everything below them.
    whole: Vec<PathBuf>,
    /// Drives where a folder opened is compared with the disk instead.
    checked: Vec<PathBuf>,
    /// Left out of the scan: what happens there is not followed.
    excluded: Vec<PathBuf>,
    /// The folders each window shows.
    shown: HashMap<LensId, Vec<PathBuf>>,
    /// All of them: what happens there is taken in at once.
    shown_dirs: HashSet<PathBuf>,
    /// Taken in, put into the tree with the next flush: files' sizes and
    /// times, …
    sizes: HashMap<PathBuf, FileNow>,
    /// … what went, …
    removed: Vec<PathBuf>,
    /// … and what was renamed in its folder.
    renamed: Vec<(PathBuf, PathBuf)>,
    /// Something happened in a folder shown: flush now.
    urgent: bool,
    last_flush: Instant,
    /// Folders to list again.
    due: HashMap<PathBuf, Due>,
    /// Comparing the folders opened, with everything below them, …
    opened: Option<Sweep>,
    /// … and everything followed, after changes were lost.
    lost: Option<Sweep>,
}

/// Something happened in a folder: first and last when, and whether a
/// window shows it.
struct Due {
    first: Instant,
    last: Instant,
    shown: bool,
    /// Its own time on disk, if compared.
    time: Option<i64>,
}

impl Follow {
    /// `None` if the system offers no watching; `tap` hears each change as it
    /// is reported (see `Watcher::with_tap`).
    pub fn new(tap: Option<Tap>) -> Option<Self> {
        Some(Self {
            watcher: Watcher::with_tap(tap)?,
            whole: Vec::new(),
            checked: Vec::new(),
            excluded: Vec::new(),
            shown: HashMap::new(),
            shown_dirs: HashSet::new(),
            sizes: HashMap::new(),
            removed: Vec::new(),
            renamed: Vec::new(),
            urgent: false,
            last_flush: Instant::now(),
            due: HashMap::new(),
            opened: None,
            lost: None,
        })
    }

    /// For a new tree: watch the drives `whole` with everything below
    /// them; on those `checked` compare a folder opened with the disk;
    /// leave out what the scan leaves out.
    pub fn follow_whole(&mut self, whole: Vec<PathBuf>, checked: Vec<PathBuf>, excluded: Vec<PathBuf>) {
        self.whole = whole;
        self.checked = checked;
        self.excluded = excluded;
        self.watch();
    }

    /// A new tree: what was taken in for the old one is dropped (the new
    /// one is read from the disk anyway).
    pub fn restart(&mut self) {
        let _ = self.watcher.changes(usize::MAX);
        self.sizes.clear();
        self.removed.clear();
        self.renamed.clear();
        self.due.clear();
        self.opened = None;
        self.lost = None;
    }

    /// The window with `lens` shows `dirs`. A folder opened where its drive
    /// is not watched whole is compared with the disk, with everything
    /// below it (in `tree`).
    pub fn show(&mut self, lens: LensId, dirs: Vec<PathBuf>, tree: &SharedFsTree) {
        if self.shown.get(&lens) == Some(&dirs) {
            return;
        }
        let opened: Vec<PathBuf> = dirs
            .iter()
            .filter(|dir| !self.shown_dirs.contains(*dir))
            .filter(|dir| self.checked.iter().any(|root| dir.starts_with(root)) && !self.whole.iter().any(|root| dir.starts_with(root)))
            .cloned()
            .collect();
        if !opened.is_empty() {
            // Gathered on the sweep's thread: below the top of a drive, very
            // many.
            self.opened = Some(Sweep::start(tree, move |tree| {
                let mut folders: Vec<(NodeId, i64)> =
                    opened.iter().filter_map(|dir| tree.find_path(dir)).flat_map(|id| tree.listed_folders_below(id)).collect();
                // The nearest are compared first (taken from the end).
                folders.reverse();
                folders
            }));
        }
        self.shown.insert(lens, dirs);
        self.watch();
    }

    /// The window with `lens` is gone.
    pub fn forget(&mut self, lens: LensId) {
        if self.shown.remove(&lens).is_some() {
            self.watch();
        }
    }

    /// Still comparing a folder opened with the disk.
    #[cfg(test)]
    pub fn comparing(&self) -> bool {
        self.opened.is_some()
    }

    /// The drives whole, and the folders shown that are not on one of
    /// them on their own.
    fn watch(&mut self) {
        self.shown_dirs = self.shown.values().flatten().cloned().collect();
        let mut dirs: Vec<(PathBuf, bool)> = self.whole.iter().map(|dir| (dir.clone(), true)).collect();
        let mut alone: Vec<&PathBuf> = self.shown_dirs.iter().filter(|dir| !self.whole.iter().any(|w| dir.starts_with(w))).collect();
        alone.sort();
        dirs.extend(alone.into_iter().map(|dir| (dir.clone(), false)));
        self.watcher.set(&dirs);
    }

    /// Puts what happened into `tree` – `shared` holds it, held here to be
    /// changed –; returns the folders to list again.
    pub fn take(&mut self, tree: &mut FsTree, shared: &SharedFsTree) -> Vec<NodeId> {
        let now = Instant::now();
        for change in self.watcher.changes(CHANGES_PER_TICK) {
            self.take_in(change, shared, now);
        }
        self.compare(tree, now);
        let ready = |due: &Due| now.duration_since(due.last) >= CALM || now.duration_since(due.first) >= AT_LATEST;
        let flush =
            self.urgent || now.duration_since(self.last_flush) >= FLUSH || self.due.values().any(|due| due.shown && ready(due));
        if !flush {
            return Vec::new();
        }
        self.urgent = false;
        self.last_flush = now;

        for (from, to) in std::mem::take(&mut self.renamed) {
            let name = to.file_name().map(|n| n.to_string_lossy().into_owned());
            match (tree.find_path(&from), name) {
                (Some(node), Some(name)) => {
                    // Renamed over another entry (saving through a new file):
                    // that one is replaced.
                    if let Some(old) = tree.find_path(&to).filter(|&old| old != node) {
                        tree.remove(old);
                    }
                    tree.rename(node, &name);
                }
                _ => self.mark_parent(&to, now),
            }
        }
        // Many in one folder are found in one go (an update writing
        // thousands of files into a folder of tens of thousands).
        let removed = std::mem::take(&mut self.removed);
        for (path, node) in removed.iter().zip(tree.find_paths(&removed)) {
            match node {
                // Not what went with a folder above it already.
                Some(node) if live(tree, node) => tree.remove(node),
                Some(_) => {}
                // Not known: came and went – or its listing is to come.
                None => self.mark_parent(path, now),
            }
        }
        let (paths, sizes): (Vec<PathBuf>, Vec<FileNow>) = std::mem::take(&mut self.sizes).into_iter().unzip();
        for ((path, (size, allocated, compressed, modified)), node) in paths.iter().zip(sizes).zip(tree.find_paths(&paths)) {
            match node {
                Some(node) => tree.update_file(node, size, allocated, compressed, modified),
                None => self.mark_parent(path, now),
            }
        }

        let ready: Vec<PathBuf> = self.due.iter().filter(|(_, due)| ready(due)).map(|(dir, _)| dir.clone()).collect();
        let mut dirs = Vec::new();
        for dir in ready {
            let Some(mut due) = self.due.remove(&dir) else { continue };
            // Where the tree ends on the way: a new folder is listed with
            // the one it is in.
            let Some((node, unknown)) = tree.find_nearest(&dir) else { continue };
            let node = if tree.node(node).is_dir() { node } else { tree.node(node).parent };
            if tree.node(node).state == DirState::Pending {
                // Its listing is still to come, maybe read before the
                // change: listed again once it is there.
                if now.duration_since(due.first) <= GIVE_UP {
                    due.last = now;
                    self.due.insert(dir, due);
                }
                continue;
            }
            // Its time as compared, so the next comparison finds it as it
            // is now.
            if let (0, Some(time)) = (unknown, due.time) {
                tree.set_folder_time(node, time);
            }
            dirs.push(node);
        }
        dirs.sort_unstable();
        dirs.dedup();
        dirs
    }

    /// Takes in what the comparisons with the disk found: listed again
    /// right away (nothing to calm down) – what a folder opened holds with
    /// the next tick, the rest with the next flush.
    fn compare(&mut self, tree: &FsTree, now: Instant) {
        let mut changed = Vec::new();
        if let Some(sweep) = &mut self.opened {
            let (found, done) = sweep.step(tree, |_| true);
            self.urgent |= !found.is_empty();
            changed.extend(found);
            if done {
                self.opened = None;
            }
        }
        if let Some(sweep) = &mut self.lost {
            let (whole, checked, shown) = (&self.whole, &self.checked, &self.shown_dirs);
            // Where the drive is not watched whole: only the folders shown.
            let followed = |dir: &Path| {
                whole.iter().any(|root| dir.starts_with(root)) || (checked.iter().any(|root| dir.starts_with(root)) && shown.contains(dir))
            };
            let (found, done) = sweep.step(tree, followed);
            changed.extend(found);
            if done {
                self.lost = None;
            }
        }
        let long_ago = now.checked_sub(AT_LATEST).unwrap_or(now);
        for (dir, time) in changed {
            let shown = self.shown_dirs.contains(&dir);
            let due = self.due.entry(dir).or_insert(Due { first: long_ago, last: long_ago, shown, time: None });
            due.time = time;
        }
    }

    fn take_in(&mut self, change: Change, shared: &SharedFsTree, now: Instant) {
        match change {
            // All the folders read: gathered on the sweep's thread, once
            // the tree is let go.
            Change::Lost => self.lost = Some(Sweep::start(shared, FsTree::listed_folders)),
            Change::Modified { path, .. } | Change::Removed(path) | Change::Created(path) | Change::Unknown(path)
                if self.ignored(&path) => {}
            Change::Renamed { to, .. } if self.ignored(&to) => {}
            Change::Modified { path, size, allocated, compressed, modified } => {
                self.urgent |= self.in_shown(&path);
                self.sizes.insert(path, (size, allocated, compressed, modified));
            }
            Change::Removed(path) => {
                self.urgent |= self.in_shown(&path);
                self.sizes.remove(&path);
                self.removed.push(path);
            }
            Change::Renamed { from, to } => {
                self.urgent |= self.in_shown(&to);
                if from.parent() == to.parent() {
                    self.renamed.push((from, to));
                } else {
                    self.removed.push(from);
                    self.mark_parent(&to, now);
                }
            }
            Change::Created(path) => self.mark_parent(&path, now),
            Change::Unknown(dir) => self.mark(dir, now),
        }
    }

    /// Left out of the scan – unless on a drive of its own there (macOS:
    /// the volumes in /Volumes).
    fn ignored(&self, path: &Path) -> bool {
        let roots = || self.whole.iter().chain(&self.checked);
        self.excluded.iter().any(|dir| path.starts_with(dir))
            && !roots().any(|root| path.starts_with(root) && self.excluded.iter().any(|dir| root.starts_with(dir)))
    }

    /// In a folder a window shows.
    fn in_shown(&self, path: &Path) -> bool {
        path.parent().is_some_and(|dir| self.shown_dirs.contains(dir))
    }

    fn mark_parent(&mut self, path: &Path, now: Instant) {
        if let Some(dir) = path.parent() {
            self.mark(dir.to_path_buf(), now);
        }
    }

    /// Something happened in `dir`: listed again once it calmed down.
    fn mark(&mut self, dir: PathBuf, now: Instant) {
        let shown = self.shown_dirs.contains(&dir);
        self.due.entry(dir).and_modify(|due| due.last = now).or_insert(Due { first: now, last: now, shown, time: None });
    }
}

/// The folders read, compared with the disk on a thread of its own.
struct Sweep {
    /// The folders to compare, gathered from the tree on the thread.
    gathered: Option<Receiver<Vec<(NodeId, i64)>>>,
    /// Still to hand over, with their time as known.
    left: Vec<(NodeId, i64)>,
    /// To the thread: folders and their times as known.
    to: Option<Sender<Vec<(PathBuf, i64)>>>,
    /// From it: those that changed, with their time now (`None`: gone).
    from: Receiver<Vec<(PathBuf, Option<i64>)>>,
    /// Handed over, not back yet.
    out: usize,
}

impl Sweep {
    /// Compares the folders `gather` finds in `tree` (with their times as
    /// known), from the last on. They are gathered on the sweep's thread
    /// – all of them, or all below a big folder, are very many –, which
    /// reads the tree once the window lets it go.
    fn start(tree: &SharedFsTree, gather: impl FnOnce(&FsTree) -> Vec<(NodeId, i64)> + Send + 'static) -> Self {
        let (to, jobs) = channel::<Vec<(PathBuf, i64)>>();
        let (found, from) = channel();
        let (gathered_to, gathered) = channel();
        let tree = tree.clone();
        let spawned = std::thread::Builder::new().name("platzwart-sweep".into()).spawn(move || {
            let folders = gather(&tree.read());
            drop(tree);
            if gathered_to.send(folders).is_err() {
                return;
            }
            for batch in jobs {
                let changed: Vec<(PathBuf, Option<i64>)> = batch
                    .into_iter()
                    .map(|(dir, known)| (time_on_disk(&dir), dir, known))
                    .filter(|(now, _, known)| *now != Some(*known))
                    .map(|(now, dir, _)| (dir, now))
                    .collect();
                if found.send(changed).is_err() {
                    break;
                }
            }
        });
        Self { gathered: spawned.is_ok().then_some(gathered), left: Vec::new(), to: spawned.ok().map(|_| to), from, out: 0 }
    }

    /// Hands over the next folders `followed` (two batches at most are on
    /// their way), takes back those that changed; `true` once all are
    /// compared.
    fn step(&mut self, tree: &FsTree, followed: impl Fn(&Path) -> bool) -> (Vec<(PathBuf, Option<i64>)>, bool) {
        if let Some(gathered) = &self.gathered {
            match gathered.try_recv() {
                Ok(folders) => {
                    self.left = folders;
                    self.gathered = None;
                }
                Err(TryRecvError::Empty) => return (Vec::new(), false),
                Err(TryRecvError::Disconnected) => return (Vec::new(), true),
            }
        }
        if self.out < 2
            && let Some(to) = &self.to
        {
            let from = self.left.len().saturating_sub(SWEEP_PER_TICK);
            let batch: Vec<(PathBuf, i64)> = self
                .left
                .drain(from..)
                // Rows may have moved since (listed again).
                .map(|(id, known)| (tree.path(tree.moved(id).unwrap_or(id)), known))
                .filter(|(dir, _)| followed(dir))
                .collect();
            if to.send(batch).is_ok() {
                self.out += 1;
            } else {
                self.left.clear();
            }
            if self.left.is_empty() {
                self.to = None;
            }
        }
        let mut changed = Vec::new();
        loop {
            match self.from.try_recv() {
                Ok(batch) => {
                    self.out -= 1;
                    changed.extend(batch);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return (changed, true),
            }
        }
        (changed, self.to.is_none() && self.out == 0)
    }
}

/// Neither removed nor below something removed.
fn live(tree: &FsTree, node: NodeId) -> bool {
    !tree.ancestors_and_self(node).any(|a| tree.node(a).removed)
}

/// A folder's last change on disk as the tree keeps it: seconds since 1970
/// in 32 bits.
fn time_on_disk(dir: &Path) -> Option<i64> {
    let modified = std::fs::metadata(dir).ok()?.modified().ok()?;
    let seconds = modified.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Some(seconds.min(u64::from(u32::MAX)) as i64)
}

#[cfg(test)]
mod tests {
    use super::{Change, Follow};
    use platzwart_core::{FsTree, NodeId, SharedFsTree};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// Folders `a/b` and `c` with a file each, scanned; a second later
    /// (folder times count in seconds) a file is made in `b` and in `c` –
    /// nothing watches yet. The tree, `a`, `b` and `c`.
    fn changed_meanwhile(name: &str) -> (PathBuf, FsTree, [NodeId; 3]) {
        let root = std::env::temp_dir().join(format!("platzwart-follow-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("c")).unwrap();
        std::fs::write(root.join("a/b/alt.txt"), "x").unwrap();
        std::fs::write(root.join("c/alt.txt"), "x").unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let folders = ["a", "a/b", "c"].map(|dir| tree.find_path(&root.join(dir)).unwrap());
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(root.join("a/b/neu.txt"), "x").unwrap();
        std::fs::write(root.join("c/neu.txt"), "x").unwrap();
        (root, tree, folders)
    }

    /// Takes until some folders are to be listed again.
    fn listed_again(follow: &mut Follow, tree: &SharedFsTree) -> Vec<NodeId> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let dirs = follow.take(&mut tree.write(), tree);
            if !dirs.is_empty() {
                return dirs;
            }
            assert!(Instant::now() < deadline, "a changed folder is listed again");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Takes until the folder opened is compared, all of it; nothing may be
    /// listed again meanwhile.
    fn compared_unchanged(follow: &mut Follow, tree: &SharedFsTree) {
        while follow.opened.is_some() {
            assert!(follow.take(&mut tree.write(), tree).is_empty(), "nothing changed since");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(follow.take(&mut tree.write(), tree).is_empty());
        assert!(follow.due.is_empty());
    }

    /// Changes were lost: the folders read are compared with the disk, and
    /// those where a file came meanwhile – only those – are listed again.
    /// (On a drive watched whole, opening a folder compares nothing.)
    #[test]
    fn after_changes_were_lost_the_folders_are_compared() {
        let (root, tree, [a, b, c]) = changed_meanwhile("lost");
        let tree = SharedFsTree::new(tree);
        let mut follow = Follow::new(None).expect("a watcher");
        follow.follow_whole(vec![root.clone()], Vec::new(), Vec::new());
        follow.show(1, vec![root.join("a")], &tree);
        assert!(follow.opened.is_none(), "watched whole: nothing to compare");
        follow.last_flush = Instant::now() - Duration::from_secs(60);
        follow.take_in(Change::Lost, &tree, Instant::now());
        // Taken until both came: what was made just before the watching
        // began may still be reported (macOS: FSEvents lags behind), and
        // such a folder waits to calm down – listed apart from the others.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut dirs = Vec::new();
        while !(dirs.contains(&b) && dirs.contains(&c)) {
            assert!(Instant::now() < deadline, "both listed again: {dirs:?}");
            dirs.extend(listed_again(&mut follow, &tree));
        }
        let top = tree.read().find_path(&root).unwrap();
        dirs.retain(|&d| d != top);
        dirs.sort_unstable();
        dirs.dedup();
        let mut changed = [b, c];
        changed.sort_unstable();
        assert_eq!(dirs, changed, "not {a}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Where the drive is not watched whole (Linux), nothing is compared
    /// until a folder is opened: then that one with everything below it,
    /// and only what changed there is listed again. It takes its time on
    /// disk, so opened again it is not listed again.
    #[test]
    fn a_folder_opened_is_compared_with_what_is_below_it() {
        let (root, tree, [_, b, c]) = changed_meanwhile("opened");
        let tree = SharedFsTree::new(tree);
        let mut follow = Follow::new(None).expect("a watcher");
        follow.follow_whole(Vec::new(), vec![root.clone()], Vec::new());
        follow.last_flush = Instant::now() - Duration::from_secs(60);
        assert!(follow.take(&mut tree.write(), &tree).is_empty());
        assert!(follow.opened.is_none(), "nothing until a folder is opened");

        // Opened while the window holds the tree to change it: what is
        // below is gathered on the sweep's thread once it is let go.
        let held = tree.write();
        follow.show(1, vec![root.join("a")], &tree);
        assert!(follow.opened.as_ref().is_some_and(|sweep| sweep.gathered.is_some()), "gathered on its thread");
        drop(held);
        assert_eq!(listed_again(&mut follow, &tree), [b], "below the folder opened, what changed");
        compared_unchanged(&mut follow, &tree);

        follow.show(1, vec![root.join("c")], &tree);
        assert_eq!(listed_again(&mut follow, &tree), [c]);
        compared_unchanged(&mut follow, &tree);

        follow.show(1, vec![root.join("a")], &tree);
        assert!(follow.opened.is_some(), "opened again: compared again");
        compared_unchanged(&mut follow, &tree);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A folder and what was in it reported gone, the folder first: taken
    /// out once – the totals above stay right.
    #[test]
    fn gone_with_its_folder_counts_once() {
        let root = std::env::temp_dir().join(format!("platzwart-follow-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/b/x.txt"), "xyz").unwrap();
        std::fs::write(root.join("a/y.txt"), "12").unwrap();
        let shared = SharedFsTree::new(platzwart_core::scan(&root).unwrap());
        let _ = std::fs::remove_dir_all(&root);
        let mut follow = Follow::new(None).expect("a watcher");
        follow.removed = vec![root.join("a/b"), root.join("a/b/x.txt")];
        follow.urgent = true;
        follow.take(&mut shared.write(), &shared);
        let tree = shared.read();
        let a = tree.find_path(&root.join("a")).unwrap();
        assert_eq!((tree.node(a).size, tree.node(a).files), (2, 1));
        assert_eq!(tree.node(tree.find_path(&root).unwrap()).size, 2);
    }

    /// Left out of the scan is not followed – a drive of its own in there
    /// is (macOS: /Volumes/…).
    #[test]
    fn what_the_scan_leaves_out() {
        let mut follow = Follow::new(None).expect("a watcher");
        let p = |s: &str| Path::new(s).to_path_buf();
        // Only told, not watched: "/" whole would be a watch on every
        // folder of the system on Linux (inotify).
        follow.whole = vec![p("/"), p("/Volumes/Daten")];
        follow.excluded = vec![p("/Volumes"), p("/dev")];
        assert!(follow.ignored(Path::new("/dev/null")));
        assert!(follow.ignored(Path::new("/Volumes/Anderes/x")));
        assert!(!follow.ignored(Path::new("/Volumes/Daten/x")));
        assert!(!follow.ignored(Path::new("/Users/jan/x")));
    }
}
