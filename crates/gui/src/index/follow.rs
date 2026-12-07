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
//! The folders read are compared with the disk in the background – a
//! folder's time changes when entries come or go – and those that changed
//! are listed again: when the system lost changes (too many at once), and
//! now and then on drives that cannot be watched whole (Linux: inotify
//! would need a watch for every single folder; see `browse::poll_whole`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use platzwart_core::watch::{Change, Watcher};
use platzwart_core::{DirState, FsTree, LensId, NodeId};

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
/// Drives that cannot be watched whole are compared again this long after
/// the last time was done.
const POLL_EVERY: Duration = Duration::from_secs(30);

pub struct Follow {
    watcher: Watcher,
    /// Drives watched with everything below them.
    whole: Vec<PathBuf>,
    /// Drives compared with the disk now and then instead.
    polled: Vec<PathBuf>,
    /// When they are compared next (`None`: not planned, or under way).
    next_poll: Option<Instant>,
    /// Left out of the scan: what happens there is not followed.
    excluded: Vec<PathBuf>,
    /// The folders each window shows.
    shown: HashMap<LensId, Vec<PathBuf>>,
    /// All of them: what happens there is taken in at once.
    shown_dirs: HashSet<PathBuf>,
    /// Taken in, put into the tree with the next flush: files' sizes and
    /// times, …
    sizes: HashMap<PathBuf, (u64, i64)>,
    /// … what went, …
    removed: Vec<PathBuf>,
    /// … and what was renamed in its folder.
    renamed: Vec<(PathBuf, PathBuf)>,
    /// Something happened in a folder shown: flush now.
    urgent: bool,
    last_flush: Instant,
    /// Folders to list again.
    due: HashMap<PathBuf, Due>,
    /// Comparing the folders read with the disk.
    sweep: Option<Sweep>,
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
    /// `None` if the system offers no watching.
    pub fn new() -> Option<Self> {
        Some(Self {
            watcher: Watcher::new()?,
            whole: Vec::new(),
            polled: Vec::new(),
            next_poll: None,
            excluded: Vec::new(),
            shown: HashMap::new(),
            shown_dirs: HashSet::new(),
            sizes: HashMap::new(),
            removed: Vec::new(),
            renamed: Vec::new(),
            urgent: false,
            last_flush: Instant::now(),
            due: HashMap::new(),
            sweep: None,
        })
    }

    /// For a new tree: watch the drives `whole` with everything below
    /// them, compare those `polled` with the disk now and then, leave out
    /// what the scan leaves out.
    pub fn follow_whole(&mut self, whole: Vec<PathBuf>, polled: Vec<PathBuf>, excluded: Vec<PathBuf>) {
        self.whole = whole;
        self.next_poll = (!polled.is_empty()).then(|| Instant::now() + POLL_EVERY);
        self.polled = polled;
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
        self.sweep = None;
        self.next_poll = (!self.polled.is_empty()).then(|| Instant::now() + POLL_EVERY);
    }

    /// The window with `lens` shows `dirs`.
    pub fn show(&mut self, lens: LensId, dirs: Vec<PathBuf>) {
        if self.shown.get(&lens) != Some(&dirs) {
            self.shown.insert(lens, dirs);
            self.watch();
        }
    }

    /// The window with `lens` is gone.
    pub fn forget(&mut self, lens: LensId) {
        if self.shown.remove(&lens).is_some() {
            self.watch();
        }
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

    /// Puts what happened into `tree`; returns the folders to list again.
    pub fn take(&mut self, tree: &mut FsTree) -> Vec<NodeId> {
        let now = Instant::now();
        for change in self.watcher.changes(CHANGES_PER_TICK) {
            self.take_in(change, tree, now);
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
        let (paths, sizes): (Vec<PathBuf>, Vec<(u64, i64)>) = std::mem::take(&mut self.sizes).into_iter().unzip();
        for ((path, (size, modified)), node) in paths.iter().zip(sizes).zip(tree.find_paths(&paths)) {
            match node {
                Some(node) => tree.update_file(node, size, modified),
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

    /// Compares the folders read with the disk: after changes were lost,
    /// and now and then where drives cannot be watched whole.
    fn compare(&mut self, tree: &FsTree, now: Instant) {
        if self.sweep.is_none() && self.next_poll.is_some_and(|at| now >= at) {
            self.next_poll = None;
            self.sweep = Some(Sweep::start(tree));
        }
        let Some(sweep) = &mut self.sweep else { return };
        let (whole, polled, shown) = (&self.whole, &self.polled, &self.shown_dirs);
        let followed = |dir: &Path| whole.iter().chain(polled).any(|root| dir.starts_with(root)) || shown.contains(dir);
        let (changed, done) = sweep.step(tree, followed);
        if done {
            self.sweep = None;
            if !self.polled.is_empty() {
                self.next_poll = Some(now + POLL_EVERY);
            }
        }
        for (dir, time) in changed {
            let shown = self.shown_dirs.contains(&dir);
            let due = self.due.entry(dir).or_insert(Due { first: now, last: now, shown, time: None });
            due.last = now;
            due.time = time;
        }
    }

    fn take_in(&mut self, change: Change, tree: &FsTree, now: Instant) {
        match change {
            Change::Lost => self.sweep = Some(Sweep::start(tree)),
            Change::Modified { path, .. } | Change::Removed(path) | Change::Created(path) | Change::Unknown(path)
                if self.ignored(&path) => {}
            Change::Renamed { to, .. } if self.ignored(&to) => {}
            Change::Modified { path, size, modified } => {
                self.urgent |= self.in_shown(&path);
                self.sizes.insert(path, (size, modified));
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
        let roots = || self.whole.iter().chain(&self.polled);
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
    fn start(tree: &FsTree) -> Self {
        let (to, jobs) = channel::<Vec<(PathBuf, i64)>>();
        let (found, from) = channel();
        let spawned = std::thread::Builder::new().name("platzwart-sweep".into()).spawn(move || {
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
        Self { left: if spawned.is_ok() { tree.listed_folders() } else { Vec::new() }, to: spawned.ok().map(|_| to), from, out: 0 }
    }

    /// Hands over the next folders `followed` (two batches at most are on
    /// their way), takes back those that changed; `true` once all are
    /// compared.
    fn step(&mut self, tree: &FsTree, followed: impl Fn(&Path) -> bool) -> (Vec<(PathBuf, Option<i64>)>, bool) {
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
    use super::{Change, Follow, POLL_EVERY};
    use platzwart_core::{FsTree, NodeId};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// A folder `a/b` with a file, scanned; a second later (folder times
    /// count in seconds) a file is made in `b` – nothing watches yet.
    fn changed_meanwhile(name: &str) -> (PathBuf, FsTree, NodeId, NodeId) {
        let root = std::env::temp_dir().join(format!("platzwart-follow-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/b/alt.txt"), "x").unwrap();
        let tree = platzwart_core::scan(&root).unwrap();
        let (a, b) = (tree.find_path(&root.join("a")).unwrap(), tree.find_path(&root.join("a/b")).unwrap());
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(root.join("a/b/neu.txt"), "x").unwrap();
        (root, tree, a, b)
    }

    /// Takes until some folders are to be listed again.
    fn listed_again(follow: &mut Follow, tree: &mut FsTree) -> Vec<NodeId> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let dirs = follow.take(tree);
            if !dirs.is_empty() {
                return dirs;
            }
            assert!(Instant::now() < deadline, "a changed folder is listed again");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Changes were lost: the folders read are compared with the disk, and
    /// the one where a file came meanwhile – only that one – is listed
    /// again.
    #[test]
    fn after_changes_were_lost_the_folders_are_compared() {
        let (root, mut tree, a, b) = changed_meanwhile("lost");
        let mut follow = Follow::new().expect("a watcher");
        follow.follow_whole(vec![root.clone()], Vec::new(), Vec::new());
        follow.take_in(Change::Lost, &tree, Instant::now());
        let dirs = listed_again(&mut follow, &mut tree);
        assert!(dirs.contains(&b), "{dirs:?}");
        assert!(!dirs.contains(&a), "unchanged: {dirs:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A drive that cannot be watched whole (Linux) is compared now and
    /// then; a folder listed again takes its time on disk, so the next
    /// comparison leaves it.
    #[test]
    fn where_nothing_is_watched_the_folders_are_compared_now_and_then() {
        let (root, mut tree, a, b) = changed_meanwhile("poll");
        let mut follow = Follow::new().expect("a watcher");
        follow.follow_whole(Vec::new(), vec![root.clone()], Vec::new());
        assert!(follow.take(&mut tree).is_empty(), "not right away");
        follow.next_poll = Some(Instant::now());
        let dirs = listed_again(&mut follow, &mut tree);
        assert!(dirs.contains(&b) && !dirs.contains(&a), "{dirs:?}");
        while follow.sweep.is_some() {
            follow.take(&mut tree);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(follow.next_poll.is_some_and(|at| at > Instant::now() + POLL_EVERY / 2), "again in a while");

        follow.next_poll = Some(Instant::now());
        follow.last_flush = Instant::now() - Duration::from_secs(60);
        while follow.next_poll.is_none_or(|at| at <= Instant::now()) || follow.sweep.is_some() {
            assert!(!follow.take(&mut tree).contains(&b), "its time was taken: not again");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(follow.due.is_empty(), "nothing else changed");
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
        let mut tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let mut follow = Follow::new().expect("a watcher");
        follow.removed = vec![root.join("a/b"), root.join("a/b/x.txt")];
        follow.urgent = true;
        follow.take(&mut tree);
        let a = tree.find_path(&root.join("a")).unwrap();
        assert_eq!((tree.node(a).size, tree.node(a).files), (2, 1));
        assert_eq!(tree.node(tree.find_path(&root).unwrap()).size, 2);
    }

    /// Left out of the scan is not followed – a drive of its own in there
    /// is (macOS: /Volumes/…).
    #[test]
    fn what_the_scan_leaves_out() {
        let mut follow = Follow::new().expect("a watcher");
        let p = |s: &str| Path::new(s).to_path_buf();
        follow.follow_whole(vec![p("/"), p("/Volumes/Daten")], Vec::new(), vec![p("/Volumes"), p("/dev")]);
        assert!(follow.ignored(Path::new("/dev/null")));
        assert!(follow.ignored(Path::new("/Volumes/Anderes/x")));
        assert!(!follow.ignored(Path::new("/Volumes/Daten/x")));
        assert!(!follow.ignored(Path::new("/Users/jan/x")));
    }
}
