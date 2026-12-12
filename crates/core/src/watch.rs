//! Watching folders for changes made outside the app (another program saves
//! a file, a download finishes …), so the tree can follow. The app says
//! which folders to watch – whole drives with everything below them, too;
//! [`Watcher::changes`] hands over what happened.
//!
//! What can be asked of the disk is asked as the change is reported, on
//! the watcher's own thread (a file's size, whether something is really
//! gone), so taking the changes in needs no disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use notify::event::{EventKind, ModifyKind, RenameMode};
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

/// What happened to an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// A file's contents changed.
    Modified {
        /// The file.
        path: PathBuf,
        /// Its size when the change was reported.
        size: u64,
        /// What it took on the drive then.
        allocated: u64,
        /// Compressed by the file system then.
        compressed: bool,
        /// Its last change then, in seconds since 1970.
        modified: i64,
    },
    /// Deleted, or renamed to another name – gone when it was reported
    /// (saving often replaces a file: that is [`Change::Unknown`]).
    Removed(PathBuf),
    /// New, or moved here.
    Created(PathBuf),
    /// Renamed: everything below it stays as it was. Windows says so for a
    /// rename within its folder (moved to another folder, it is
    /// [`Change::Removed`] there and [`Change::Created`] here); macOS only
    /// says something happened ([`Change::Unknown`]).
    Renamed {
        /// The old path.
        from: PathBuf,
        /// The new one.
        to: PathBuf,
    },
    /// Something happened in this folder that is not more precise.
    Unknown(PathBuf),
    /// Changes were lost – too many at once for the system to keep –:
    /// anything watched may have changed.
    Lost,
}

/// As reported: a rename comes in two, the old name and right after it
/// the new one (see [`Watcher::changes`]).
#[derive(Clone)]
enum Raw {
    Change(Change),
    /// The old name, and whether nothing is there now (a case-only rename
    /// leaves it findable).
    From(PathBuf, bool),
    To(PathBuf),
}

/// Hears each change as it is reported (see [`Watcher::with_tap`]).
pub type Tap = Box<dyn FnMut(&[Change]) + Send>;

/// Watches the folders the app names and collects what changes there.
pub struct Watcher {
    inner: RecommendedWatcher,
    /// Folders watched, and whether with everything below them.
    watched: HashMap<PathBuf, bool>,
    rx: Receiver<Raw>,
    /// An old name whose new one is still to come.
    from: Option<(PathBuf, bool)>,
}

impl Watcher {
    /// `None` if the system offers no watching.
    pub fn new() -> Option<Self> {
        Self::with_tap(None)
    }

    /// Like [`Self::new`]; `tap` hears each change as it is reported, on
    /// the watcher's own thread – when it happens, not when
    /// [`Self::changes`] is called (a rename's two names as one, as there).
    pub fn with_tap(mut tap: Option<Tap>) -> Option<Self> {
        let (tx, rx) = channel();
        // The tap's old name whose new one is still to come.
        let mut held = None;
        let inner = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(mut event) = event else { return };
            event.paths = event.paths.into_iter().map(as_seen).collect();
            let raw: Vec<Raw> = match event.kind {
                EventKind::Modify(ModifyKind::Name(RenameMode::From)) if !event.need_rescan() => {
                    event.paths.iter().map(|p| Raw::From(p.clone(), std::fs::symlink_metadata(p).is_err())).collect()
                }
                EventKind::Modify(ModifyKind::Name(RenameMode::To)) if !event.need_rescan() => event.paths.iter().cloned().map(Raw::To).collect(),
                _ => changes_of(&event).into_iter().map(Raw::Change).collect(),
            };
            if let Some(tap) = &mut tap
                && !raw.is_empty()
            {
                let heard = paired(raw.clone(), &mut held);
                if !heard.is_empty() {
                    tap(&heard);
                }
            }
            for raw in raw {
                let _ = tx.send(raw);
            }
        })
        .ok()?;
        Some(Self { inner, watched: HashMap::new(), rx, from: None })
    }

    /// Watch exactly these folders (`true`: with everything below them).
    pub fn set(&mut self, dirs: &[(PathBuf, bool)]) {
        let wanted: HashMap<PathBuf, bool> = dirs.iter().cloned().collect();
        let stale: Vec<PathBuf> =
            self.watched.iter().filter(|(dir, recursive)| wanted.get(*dir) != Some(recursive)).map(|(dir, _)| dir.clone()).collect();
        for dir in stale {
            let _ = self.inner.unwatch(&dir);
            self.watched.remove(&dir);
        }
        for (dir, recursive) in wanted {
            if self.watched.contains_key(&dir) {
                continue;
            }
            let mode = if recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
            if self.inner.watch(&dir, mode).is_ok() {
                self.watched.insert(dir, recursive);
            }
        }
    }

    /// What happened since the last call, at most `max` changes (the rest
    /// waits for the next call). An old name whose new one has not come
    /// yet waits for the next call, too – if nothing comes by then, it was
    /// moved out of what is watched.
    pub fn changes(&mut self, max: usize) -> Vec<Change> {
        let raw: Vec<Raw> = self.rx.try_iter().take(max).collect();
        paired(raw, &mut self.from)
    }
}

/// The changes `raw` tells, a rename's old and new name as one; an old
/// name last is `held` for what comes next – with nothing coming, it was
/// moved out of what is watched.
fn paired(raw: Vec<Raw>, held: &mut Option<(PathBuf, bool)>) -> Vec<Change> {
    if raw.is_empty() {
        return held.take().map(gone).into_iter().collect();
    }
    let mut changes = Vec::new();
    for raw in raw {
        match (raw, held.take()) {
            (Raw::To(to), Some((from, _))) => changes.push(Change::Renamed { from, to }),
            (raw, from) => {
                changes.extend(from.map(gone));
                match raw {
                    // inotify says a rename once more, both names at once.
                    Raw::Change(change @ Change::Renamed { .. }) if changes.last() == Some(&change) => {}
                    Raw::Change(change) => changes.push(change),
                    Raw::From(path, gone) => *held = Some((path, gone)),
                    Raw::To(path) => changes.push(Change::Created(path)),
                }
            }
        }
    }
    changes
}

/// A path as the tree has it. macOS keeps what the user has on a volume of
/// its own that shows under `/`; should a change there be reported under
/// `/System/Volumes/Data` (left out of the scan), it is taken where the
/// tree has it.
fn as_seen(path: PathBuf) -> PathBuf {
    if cfg!(target_os = "macos")
        && let Ok(rest) = path.strip_prefix("/System/Volumes/Data")
    {
        return Path::new("/").join(rest);
    }
    path
}

/// An old name without a new one: moved away – or there again already.
fn gone((path, gone): (PathBuf, bool)) -> Change {
    if gone { Change::Removed(path) } else { Change::Unknown(path.parent().map(Path::to_path_buf).unwrap_or_default()) }
}

fn changes_of(event: &notify::Event) -> Vec<Change> {
    if event.need_rescan() {
        return vec![Change::Lost];
    }
    let parent = |p: &Path| p.parent().map(Path::to_path_buf).unwrap_or_default();
    // Gone – or there again already (replaced): then its folder is listed again.
    let removed = |p: &PathBuf| match std::fs::symlink_metadata(p) {
        Err(_) => Change::Removed(p.clone()),
        Ok(_) => Change::Unknown(parent(p)),
    };
    match event.kind {
        EventKind::Access(_) => Vec::new(),
        EventKind::Create(_) => event.paths.iter().cloned().map(Change::Created).collect(),
        EventKind::Remove(_) => event.paths.iter().map(removed).collect(),
        // Both names at once (inotify): the rename itself.
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if event.paths.len() == 2 => {
            vec![Change::Renamed { from: event.paths[0].clone(), to: event.paths[1].clone() }]
        }
        EventKind::Modify(ModifyKind::Name(_)) => event.paths.iter().map(|p| Change::Unknown(parent(p))).collect(),
        // A folder "changes" when its entries do: those are reported each.
        EventKind::Modify(_) => event.paths.iter().filter_map(|p| modified(p)).collect(),
        EventKind::Any | EventKind::Other => event.paths.iter().map(|p| Change::Unknown(parent(p))).collect(),
    }
}

/// A file changed: its size and time now. Nothing for a folder or what is
/// gone already (that is reported of its own).
fn modified(path: &Path) -> Option<Change> {
    let meta = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
    let modified = meta.modified().map_or(0, crate::scan::unix_seconds);
    let allocated = crate::scan::allocated_size(path).unwrap_or(meta.len());
    let compressed = crate::scan::compressed_of(&meta);
    Some(Change::Modified { path: path.to_path_buf(), size: meta.len(), allocated, compressed, modified })
}

#[cfg(test)]
mod tests {
    use super::{Change, Watcher};
    use std::time::{Duration, Instant};

    /// Waits up to two seconds for a change matching `wanted`.
    fn wait_for(watcher: &mut Watcher, wanted: impl Fn(&Change) -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if watcher.changes(usize::MAX).iter().any(&wanted) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn sees_files_appear_change_and_go() {
        let dir = std::env::temp_dir().join(format!("platzwart-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut watcher = Watcher::new().expect("a watcher");
        watcher.set(&[(dir.clone(), false)]);

        let file = dir.join("a.txt");
        std::fs::write(&file, "1").unwrap();
        assert!(wait_for(&mut watcher, |c| matches!(c, Change::Created(p) | Change::Modified { path: p, .. } if *p == file)));
        std::fs::write(&file, "12345").unwrap();
        assert!(wait_for(&mut watcher, |c| matches!(c, Change::Modified { path, size: 5, .. } if *path == file)), "with the size it has now");
        std::fs::remove_file(&file).unwrap();
        assert!(wait_for(&mut watcher, |c| matches!(c, Change::Removed(p) if *p == file)));

        watcher.set(&[]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Watched with everything below it: what happens deep down is seen.
    #[test]
    fn sees_deep_down() {
        let dir = std::env::temp_dir().join(format!("platzwart-watch-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        let mut watcher = Watcher::new().expect("a watcher");
        watcher.set(&[(dir.clone(), true)]);

        let file = dir.join("a/b/tief.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(wait_for(&mut watcher, |c| matches!(c, Change::Created(p) if *p == file)));

        watcher.set(&[]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder renamed: one change, old and new path together. Moved to
    /// another folder: gone there, new here; moved out of what is watched:
    /// gone.
    #[test]
    #[cfg(windows)]
    fn renamed_and_moved() {
        let dir = std::env::temp_dir().join(format!("platzwart-watch-renamed-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("platzwart-watch-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(dir.join("alt/drin")).unwrap();
        std::fs::create_dir_all(dir.join("Ziel")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let mut watcher = Watcher::new().expect("a watcher");
        watcher.set(&[(dir.clone(), true)]);

        let (alt, neu) = (dir.join("alt"), dir.join("neu"));
        std::fs::rename(&alt, &neu).unwrap();
        assert!(wait_for(&mut watcher, |c| *c == Change::Renamed { from: alt.clone(), to: neu.clone() }));
        let moved = dir.join("Ziel/neu");
        std::fs::rename(&neu, &moved).unwrap();
        assert!(wait_for(&mut watcher, |c| *c == Change::Created(moved.clone())), "moved to another folder");
        std::fs::rename(&moved, outside.join("neu")).unwrap();
        assert!(wait_for(&mut watcher, |c| *c == Change::Removed(moved.clone())), "moved out of what is watched");

        watcher.set(&[]);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// Events lost (the system's buffer ran over): that is said; a removal
    /// of what is there again counts as a change in its folder.
    #[test]
    fn lost_and_replaced() {
        use notify::event::{EventKind, Flag, RemoveKind};
        let lost = notify::Event::new(EventKind::Other).set_flag(Flag::Rescan);
        assert_eq!(super::changes_of(&lost), [Change::Lost]);

        let dir = std::env::temp_dir().join(format!("platzwart-watch-replaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("da.txt"), "x").unwrap();
        let removed = |name: &str| notify::Event::new(EventKind::Remove(RemoveKind::File)).add_path(dir.join(name));
        assert_eq!(super::changes_of(&removed("da.txt")), [Change::Unknown(dir.clone())], "there again");
        assert_eq!(super::changes_of(&removed("weg.txt")), [Change::Removed(dir.join("weg.txt"))]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Old and new name as one rename – once, though inotify says it again
    /// with both names; an old name alone waits one call, then it is gone
    /// (or there again: its folder changed); a new name alone is new.
    #[test]
    fn old_and_new_names_paired() {
        use super::{Raw, paired};
        use std::path::PathBuf;
        let p = PathBuf::from;
        let renamed = Change::Renamed { from: p("/a/alt"), to: p("/a/neu") };
        let mut held = None;
        let raw = vec![Raw::From(p("/a/alt"), true), Raw::To(p("/a/neu")), Raw::Change(renamed.clone())];
        assert_eq!(paired(raw, &mut held), [renamed]);

        assert_eq!(paired(vec![Raw::From(p("/a/weg"), true)], &mut held), [], "its new name may come next");
        assert_eq!(paired(vec![Raw::To(p("/a/da"))], &mut held), [Change::Renamed { from: p("/a/weg"), to: p("/a/da") }]);
        assert_eq!(paired(vec![Raw::From(p("/a/weg"), true)], &mut held), []);
        assert_eq!(paired(Vec::new(), &mut held), [Change::Removed(p("/a/weg"))], "nothing came: moved away");
        let raw = vec![Raw::From(p("/a/Gross"), false), Raw::Change(Change::Created(p("/b/x"))), Raw::To(p("/a/neu"))];
        assert_eq!(paired(raw, &mut held), [Change::Unknown(p("/a")), Change::Created(p("/b/x")), Change::Created(p("/a/neu"))]);
    }

    /// On macOS the user's files are where the tree has them, also if
    /// reported on the data volume; elsewhere paths stay as they are.
    #[test]
    fn where_the_tree_has_it() {
        use std::path::PathBuf;
        let data = PathBuf::from("/System/Volumes/Data/Users/jan/neu.txt");
        let seen = if cfg!(target_os = "macos") { PathBuf::from("/Users/jan/neu.txt") } else { data.clone() };
        assert_eq!(super::as_seen(data), seen);
        assert_eq!(super::as_seen(PathBuf::from("/Users/jan")), PathBuf::from("/Users/jan"));
        assert_eq!(super::as_seen(PathBuf::from("/System/Volumes/Preboot/x")), PathBuf::from("/System/Volumes/Preboot/x"));
    }
}
