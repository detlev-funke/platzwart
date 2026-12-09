//! What an own change on disk did – a paste, a drop, a new item, an
//! extraction, a rename, an undo – told so the lists can follow it without
//! reading anything anew: the folders whose entries changed are only listed
//! again, so the rows that were there stay where they are and nothing
//! flickers; what came is selected (see `Platzwart::show_change`).
//!
//! For a paste or a drop, what came is found by looking at the folder's own
//! entries before and after ([`Entries`], [`since`]); an extraction says
//! what it made ([`created`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// What changed on disk.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct OwnChange {
    /// Folders whose own entries changed: listed again.
    pub dirs: Vec<PathBuf>,
    /// Renamed within their folder, (from, to): the rows just take the new
    /// name.
    pub renamed: Vec<(PathBuf, PathBuf)>,
    /// Entries that went (moved away, taken out): they leave the lists at
    /// once.
    pub gone: Vec<PathBuf>,
    /// Folders that were there and that something went into: what is in
    /// them is read again.
    pub into: Vec<PathBuf>,
    /// What came, to be selected: new entries, files written over, folders
    /// pasted into.
    pub select: Vec<PathBuf>,
}

impl OwnChange {
    /// Entries moved or renamed, (from, to): those that stay in their
    /// folder are renamed in place, the folders on both sides are listed
    /// again (`more_dirs` too: folders made or removed for them), and
    /// where they went is selected.
    pub fn moved(pairs: &[(PathBuf, PathBuf)], more_dirs: &[PathBuf]) -> Self {
        let parents = pairs.iter().flat_map(|(from, to)| [from, to]).chain(more_dirs).filter_map(|p| p.parent().map(Path::to_path_buf));
        let dirs: BTreeSet<PathBuf> = parents.collect();
        Self {
            dirs: dirs.into_iter().collect(),
            renamed: pairs.iter().filter(|(from, to)| from.parent() == to.parent()).cloned().collect(),
            select: pairs.iter().map(|(_, to)| to.clone()).collect(),
            ..Self::default()
        }
    }

    /// Kept as it is on disk now: what went and is not there, what came
    /// and is there – an operation that partly failed or was cancelled
    /// tells all it was to do. Each one is looked at (perhaps on the
    /// network): on the thread that did the change, so the window, which
    /// takes it as it is (`Platzwart::show_change`), does not.
    pub fn on_disk(mut self) -> Self {
        let there = |path: &PathBuf| std::fs::symlink_metadata(path).is_ok();
        self.gone.retain(|path| !there(path));
        self.select.retain(there);
        self
    }
}

/// A folder's own entries: name → (a folder?, size, last written).
#[derive(Debug, Default)]
pub struct Entries(HashMap<OsString, (bool, u64, Option<SystemTime>)>);

impl Entries {
    /// The entries of `dir` now; none if it cannot be read.
    pub fn of(dir: &Path) -> Self {
        let Ok(read) = std::fs::read_dir(dir) else { return Self::default() };
        Self(
            read.flatten()
                .map(|entry| {
                    let meta = entry.metadata().ok();
                    let is_dir = meta.as_ref().is_some_and(std::fs::Metadata::is_dir);
                    let size = meta.as_ref().map_or(0, std::fs::Metadata::len);
                    (entry.file_name(), (is_dir, size, meta.and_then(|m| m.modified().ok())))
                })
                .collect(),
        )
    }
}

/// What a paste or a drop changed in `dir` since `before`. `names`: what
/// was to go there – an entry of such a name that was there already
/// counts if it changed (a file written over), and a folder always (it was
/// merged with the one pasted; what changed in it does not show on the
/// folder itself).
pub fn since(dir: &Path, before: &Entries, names: &[OsString]) -> OwnChange {
    let key = |name: &OsString| name.to_string_lossy().to_lowercase();
    let names: HashSet<String> = names.iter().map(key).collect();
    let mut change = OwnChange { dirs: vec![dir.to_path_buf()], ..OwnChange::default() };
    for (name, now) in Entries::of(dir).0 {
        let path = dir.join(&name);
        match before.0.get(&name) {
            None => change.select.push(path),
            Some(was) if names.contains(&key(&name)) => {
                if now.0 && was.0 {
                    change.into.push(path.clone());
                    change.select.push(path);
                } else if now != *was {
                    change.select.push(path);
                }
            }
            Some(_) => {}
        }
    }
    change.select.sort();
    change.into.sort();
    change
}

/// What an extraction into `dir` made, from what it says it `created`: the
/// topmost new folders and the new files in folders that were there. At
/// the top of `dir` each is selected; a folder that was there and that
/// something went into is read again.
pub fn created(dir: &Path, created: &[PathBuf]) -> OwnChange {
    let made: HashSet<&PathBuf> = created.iter().collect();
    let (mut select, mut into) = (BTreeSet::new(), BTreeSet::new());
    for path in created {
        let Some(Component::Normal(first)) = path.strip_prefix(dir).ok().and_then(|rest| rest.components().next()) else { continue };
        let top = dir.join(first);
        if !made.contains(&top) {
            into.insert(top.clone());
        }
        select.insert(top);
    }
    OwnChange { dirs: vec![dir.to_path_buf()], into: into.into_iter().collect(), select: select.into_iter().collect(), ..OwnChange::default() }
}

#[cfg(test)]
mod tests {
    use super::{Entries, OwnChange, created, since};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    /// New entries, a file written over and a folder pasted into are
    /// selected, only the folder is read again; a file left as it was
    /// (Explorer: "Skip") and what had nothing to do with it are not.
    #[test]
    fn what_a_paste_left() {
        let dir = std::env::temp_dir().join(format!("platzwart-landed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Ordner")).unwrap();
        for name in ["alt.txt", "ersetzt.txt", "übersprungen.txt"] {
            std::fs::write(dir.join(name), "vorher").unwrap();
        }
        // Copying keeps the time of the original: a day before.
        let earlier = SystemTime::now() - Duration::from_secs(86_400);
        std::fs::File::options().write(true).open(dir.join("ersetzt.txt")).unwrap().set_modified(earlier).unwrap();
        let before = Entries::of(&dir);

        std::fs::write(dir.join("neu.txt"), "neu").unwrap();
        std::fs::write(dir.join("neu (2).txt"), "neu").unwrap();
        std::fs::create_dir(dir.join("Neuer Ordner")).unwrap();
        std::fs::write(dir.join("ersetzt.txt"), "nachher, länger").unwrap();
        std::fs::write(dir.join("Ordner").join("drin.txt"), "x").unwrap();
        let names: Vec<OsString> =
            ["neu.txt", "ERSETZT.txt", "übersprungen.txt", "Ordner", "Neuer Ordner"].map(OsString::from).to_vec();
        let change = since(&dir, &before, &names);

        let select: Vec<_> = change.select.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(select, ["Neuer Ordner", "Ordner", "ersetzt.txt", "neu (2).txt", "neu.txt"]);
        assert_eq!(change.into, [dir.join("Ordner")]);
        assert_eq!(change.dirs, std::slice::from_ref(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder that cannot be read: nothing came, nothing to read again.
    #[test]
    fn a_folder_that_is_gone() {
        let gone = std::env::temp_dir().join(format!("platzwart-landed-gone-{}", std::process::id()));
        let before = Entries::of(&gone);
        let change = since(&gone, &before, &[OsString::from("a")]);
        assert_eq!((change.select.len(), change.into.len()), (0, 0));
    }

    /// Extracted: at the top each new entry once, and a folder that was
    /// there with new files in it (read again).
    #[test]
    fn what_an_extraction_made() {
        let dir = Path::new("C:/Ziel");
        let made: Vec<PathBuf> = ["C:/Ziel/neu.txt", "C:/Ziel/Neu", "C:/Ziel/Da/a.txt", "C:/Ziel/Da/Tief/b.txt", "C:/anderswo.txt"]
            .map(PathBuf::from)
            .to_vec();
        let change = created(dir, &made);
        assert_eq!(change.select, ["C:/Ziel/Da", "C:/Ziel/Neu", "C:/Ziel/neu.txt"].map(PathBuf::from));
        assert_eq!(change.into, [PathBuf::from("C:/Ziel/Da")]);
        assert_eq!(change.dirs, [dir.to_path_buf()]);
    }

    /// Renamed in its folder: in place; moved to another folder: both
    /// folders listed again; where each went is selected.
    #[test]
    fn moved_and_renamed() {
        let p = PathBuf::from;
        let pairs = [(p("C:/a/x.txt"), p("C:/a/y.txt")), (p("C:/a/z.txt"), p("C:/b/neu/z.txt"))];
        let change = OwnChange::moved(&pairs, &[p("C:/b/neu")]);
        assert_eq!(change.renamed, [(p("C:/a/x.txt"), p("C:/a/y.txt"))]);
        assert_eq!(change.dirs, [p("C:/a"), p("C:/b"), p("C:/b/neu")]);
        assert_eq!(change.select, [p("C:/a/y.txt"), p("C:/b/neu/z.txt")]);
    }

    /// What did not go, and what did not come, is left out.
    #[test]
    fn as_it_is_on_disk() {
        let dir = std::env::temp_dir().join(format!("platzwart-on-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("da.txt"), "").unwrap();
        let (there, not) = (dir.join("da.txt"), dir.join("weg.txt"));
        let change = OwnChange { gone: vec![there.clone(), not.clone()], select: vec![there.clone(), not.clone()], ..OwnChange::default() }.on_disk();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(change.gone, [not]);
        assert_eq!(change.select, [there]);
    }
}
