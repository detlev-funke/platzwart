//! Watching folders for changes made outside the app (another program saves
//! a file, a download finishes …), so the tree can follow. The app says
//! which folders to watch; [`Watcher::changes`] hands over what happened.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use notify::event::{EventKind, ModifyKind, RenameMode};
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

/// What happened to an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Its contents or size changed (a file).
    Modified(PathBuf),
    /// Deleted, or renamed to another name.
    Removed(PathBuf),
    /// New, or renamed to this name.
    Created(PathBuf),
    /// Something happened in this folder that is not more precise.
    Unknown(PathBuf),
}

/// Watches the folders the app names and collects what changes there.
pub struct Watcher {
    inner: RecommendedWatcher,
    /// Folders watched, and whether with everything below them.
    watched: HashMap<PathBuf, bool>,
    rx: Receiver<Change>,
}

impl Watcher {
    /// `None` if the system offers no watching.
    pub fn new() -> Option<Self> {
        let (tx, rx) = channel();
        let inner = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            for change in changes_of(&event) {
                let _ = tx.send(change);
            }
        })
        .ok()?;
        Some(Self { inner, watched: HashMap::new(), rx })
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
    /// waits for the next call).
    pub fn changes(&self, max: usize) -> Vec<Change> {
        self.rx.try_iter().take(max).collect()
    }
}

fn changes_of(event: &notify::Event) -> Vec<Change> {
    let parent = |p: &Path| p.parent().map(Path::to_path_buf).unwrap_or_default();
    match event.kind {
        EventKind::Access(_) => Vec::new(),
        EventKind::Create(_) => event.paths.iter().cloned().map(Change::Created).collect(),
        EventKind::Remove(_) => event.paths.iter().cloned().map(Change::Removed).collect(),
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => event.paths.iter().cloned().map(Change::Removed).collect(),
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => event.paths.iter().cloned().map(Change::Created).collect(),
        EventKind::Modify(ModifyKind::Name(_)) => event.paths.iter().map(|p| Change::Unknown(parent(p))).collect(),
        EventKind::Modify(_) => event.paths.iter().cloned().map(Change::Modified).collect(),
        EventKind::Any | EventKind::Other => event.paths.iter().map(|p| Change::Unknown(parent(p))).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, Watcher};
    use std::time::{Duration, Instant};

    /// Waits up to two seconds for a change matching `wanted`.
    fn wait_for(watcher: &Watcher, wanted: impl Fn(&Change) -> bool) -> bool {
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
        assert!(wait_for(&watcher, |c| matches!(c, Change::Created(p) | Change::Modified(p) if *p == file)));
        std::fs::write(&file, "12345").unwrap();
        assert!(wait_for(&watcher, |c| matches!(c, Change::Modified(p) if *p == file)));
        std::fs::remove_file(&file).unwrap();
        assert!(wait_for(&watcher, |c| matches!(c, Change::Removed(p) if *p == file)));

        watcher.set(&[]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
