//! Undo for file operations: the app records what each operation did, and
//! "Undo" (Ctrl+Z) reverses the most recent one – renamed and moved entries
//! go back (folders that were removed come back, folders that were created
//! go), copies and newly created entries go to the Recycle Bin, and
//! entries moved to the Recycle Bin are restored from it.

use std::path::{Path, PathBuf};

use platzwart_core::rename::{self, Applied};

use crate::own_change::OwnChange;

/// How many operations can be undone.
const KEEP: usize = 100;

pub enum Entry {
    /// Renamed or moved, one entry or many.
    Moved(Applied),
    /// Copies that were made.
    Copied(Vec<PathBuf>),
    /// Folders or files that were created.
    Created(Vec<PathBuf>),
    /// Entries moved to the Recycle Bin, and when (seconds since 1970);
    /// `places`: where in the trash each one is, in the same order, where
    /// that was told (macOS) – else empty.
    Trashed { paths: Vec<PathBuf>, at: i64, places: Vec<PathBuf> },
}

#[derive(Default)]
pub struct History {
    done: Vec<(String, Entry)>,
    /// An undo is being done (on a thread): the next waits for it.
    pub undoing: bool,
}

impl History {
    /// Records an operation, described for the "Undo …" tooltip.
    pub fn push(&mut self, label: String, entry: Entry) {
        self.done.push((label, entry));
        if self.done.len() > KEEP {
            self.done.remove(0);
        }
    }

    /// What "Undo" would undo.
    pub fn last_label(&self) -> Option<&str> {
        self.done.last().map(|(label, _)| label.as_str())
    }

    pub fn pop(&mut self) -> Option<(String, Entry)> {
        self.done.pop()
    }

    /// The entry made last (`from`) got its name: undoing it takes it
    /// away under that – still one step.
    pub fn renamed_created(&mut self, from: &Path, to: &Path) {
        if let Some((_, Entry::Created(paths))) = self.done.last_mut()
            && paths.len() == 1
            && paths[0] == from
        {
            paths[0] = to.to_path_buf();
        }
    }

    /// The entry made last went again: so does its step.
    pub fn forget_created(&mut self, path: &Path) {
        if matches!(self.done.last(), Some((_, Entry::Created(paths))) if paths.len() == 1 && paths[0] == path) {
            self.done.pop();
        }
    }
}

/// Moved pairs, as if renamed one by one (for moves through the shell).
pub fn moved(pairs: Vec<(PathBuf, PathBuf)>) -> Entry {
    Entry::Moved(Applied { moved: pairs, ..Default::default() })
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// What [`reverse`] did.
pub struct Reversed {
    /// What changed on disk, for the lists to follow: what went back or
    /// came back is selected, what was taken out goes.
    pub change: OwnChange,
    /// Entries that could not go back because their old name is taken now
    /// (nothing is replaced): (where each still is, where it was to go).
    pub taken: Vec<(PathBuf, PathBuf)>,
    /// Entries to go back to another drive: no renaming takes them there,
    /// a move by the shell does (where each still is, where it was).
    pub elsewhere: Vec<(PathBuf, PathBuf)>,
    /// What did not go back, to be undone again, and why.
    pub left: Option<(Entry, String)>,
}

/// Reverses `entry`: what it did, or what went wrong.
pub fn reverse(entry: &Entry) -> Result<Reversed, String> {
    let done = |change| Ok(Reversed { change, taken: Vec::new(), elsewhere: Vec::new(), left: None });
    let parents = |paths: &mut dyn Iterator<Item = &PathBuf>| -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = paths.filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
        dirs.sort();
        dirs.dedup();
        dirs
    };
    match entry {
        Entry::Moved(applied) => {
            let undone = rename::undo(applied);
            // Folders made again, and those made for it that went.
            let dirs: Vec<PathBuf> = applied.removed_dirs.iter().chain(&undone.removed_dirs).cloned().collect();
            // What failed stays to be undone again (each error names where
            // the entry is: where it went).
            let left = undone.errors.first().map(|(path, err)| {
                let failed: Vec<&PathBuf> = undone.errors.iter().map(|(at, _)| at).collect();
                let pairs = applied.moved.iter().filter(|(_, to)| failed.contains(&to)).cloned().collect();
                (moved(pairs), format!("{}: {err}", path.display()))
            });
            Ok(Reversed { change: OwnChange::moved(&undone.moved, &dirs), taken: undone.taken, elsewhere: undone.elsewhere, left })
        }
        Entry::Copied(paths) | Entry::Created(paths) => {
            let existing: Vec<&PathBuf> = paths.iter().filter(|p| p.exists()).collect();
            if !existing.is_empty() {
                trash::delete_all(&existing).map_err(|e| e.to_string())?;
            }
            done(OwnChange { dirs: parents(&mut paths.iter()), gone: paths.clone(), ..OwnChange::default() })
        }
        Entry::Trashed { paths, at, places } => {
            let result = restore(paths, places, *at);
            let changed = |back: &[PathBuf]| OwnChange { dirs: parents(&mut back.iter()), select: back.to_vec(), ..OwnChange::default() };
            match result {
                Ok(()) => done(changed(paths)),
                Err(err) => {
                    // Some may be back nonetheless (the Finder goes on past
                    // what fails): the rest stays to be undone again.
                    let is_back: Vec<bool> = paths.iter().map(|p| std::fs::symlink_metadata(p).is_ok()).collect();
                    if !is_back.contains(&true) {
                        return Err(err);
                    }
                    let back: Vec<PathBuf> = paths.iter().zip(&is_back).filter(|(_, b)| **b).map(|(p, _)| p.clone()).collect();
                    let rest = |all: &[PathBuf]| -> Vec<PathBuf> { all.iter().zip(&is_back).filter(|(_, b)| !**b).map(|(p, _)| p.clone()).collect() };
                    let left = Entry::Trashed { paths: rest(paths), at: *at, places: if places.is_empty() { Vec::new() } else { rest(places) } };
                    Ok(Reversed { change: changed(&back), taken: Vec::new(), elsewhere: Vec::new(), left: Some((left, err)) })
                }
            }
        }
    }
}

/// Restores `paths` from the trash the Finder moved them to: `places`
/// tells where each is there.
#[cfg(target_os = "macos")]
fn restore(paths: &[PathBuf], places: &[PathBuf], _at: i64) -> Result<(), String> {
    if places.len() != paths.len() {
        return Err(tr!("Restoring from the Trash is not supported on this system").to_string());
    }
    let pairs: Vec<(PathBuf, PathBuf)> = places.iter().cloned().zip(paths.iter().cloned()).collect();
    platzwart_shell::put_back(&pairs).map_err(|e| e.to_string())
}

/// Restores `paths` from the Recycle Bin: for each, the item deleted from
/// there last, not before `at`.
#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
fn restore(paths: &[PathBuf], _places: &[PathBuf], at: i64) -> Result<(), String> {
    let mut items = trash::os_limited::list().map_err(|e| e.to_string())?;
    items.sort_by_key(|item| std::cmp::Reverse(item.time_deleted));
    let mut chosen = Vec::new();
    for path in paths {
        let found = items.iter().position(|item| item.original_path() == *path && item.time_deleted >= at - 5);
        match found {
            Some(ix) => chosen.push(items.remove(ix)),
            None if cfg!(windows) => return Err(tr!("“{name}” is no longer in the Recycle Bin", name = path.display())),
            None => return Err(tr!("“{name}” is no longer in the Trash", name = path.display())),
        }
    }
    trash::os_limited::restore_all(chosen).map_err(|e| e.to_string())
}

#[cfg(not(any(windows, unix)))]
fn restore(_: &[PathBuf], _: &[PathBuf], _: i64) -> Result<(), String> {
    Err(tr!("Restoring from the Trash is not supported on this system").to_string())
}

#[cfg(test)]
mod tests {
    use super::{Entry, History, moved, reverse};
    use std::path::PathBuf;

    #[test]
    fn a_move_is_undone() {
        let dir = std::env::temp_dir().join(format!("platzwart-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("b")).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::rename(dir.join("a.txt"), dir.join("b/a.txt")).unwrap();

        let mut history = History::default();
        history.push("Move".into(), moved(vec![(dir.join("a.txt"), dir.join("b/a.txt"))]));
        assert_eq!(history.last_label(), Some("Move"));
        let (_, entry) = history.pop().unwrap();
        let change = reverse(&entry).unwrap().change;
        assert!(dir.join("a.txt").exists() && !dir.join("b/a.txt").exists());
        assert!(change.dirs.contains(&dir) && change.dirs.contains(&dir.join("b")));
        assert_eq!(change.select, [dir.join("a.txt")], "what went back is selected");
        assert!(change.renamed.is_empty(), "not in its folder: listed again");
        assert!(history.pop().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_to_trash_is_fine() {
        let gone = PathBuf::from("Z:/does/not/exist.txt");
        let change = reverse(&Entry::Created(vec![gone.clone()])).unwrap().change;
        assert_eq!(change.gone, [gone], "taken out: leaves the lists");
    }

    /// "New", then named in place: still one step, under the name given;
    /// taken back with Escape: no step at all – only a new entry's own.
    #[test]
    fn a_new_entry_is_one_step() {
        let (made, named) = (PathBuf::from("C:/x/New folder"), PathBuf::from("C:/x/Fotos"));
        let mut history = History::default();
        history.push("Move".into(), moved(vec![(PathBuf::from("C:/x/a"), PathBuf::from("C:/x/b"))]));
        history.push("New".into(), Entry::Created(vec![made.clone()]));
        history.renamed_created(&PathBuf::from("C:/x/other"), &named);
        history.renamed_created(&made, &named);
        assert!(matches!(history.done.last(), Some((_, Entry::Created(paths))) if *paths == [named.clone()]));
        history.forget_created(&made);
        assert_eq!(history.last_label(), Some("New"), "only under its name now");
        history.forget_created(&named);
        assert_eq!(history.last_label(), Some("Move"));
        history.forget_created(&PathBuf::from("C:/x/b"));
        assert_eq!(history.last_label(), Some("Move"), "nothing but a new entry's step goes");
    }
}
