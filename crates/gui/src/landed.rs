//! What a paste or a drop left in the folder it went into, found by looking
//! at the folder's own entries before and after: what to select afterwards,
//! and which folders that were there already got something written into
//! them. Only those are read again whole; the folder itself is just listed
//! again, so the rows that were there stay where they are.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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

/// What changed in a folder.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Landed {
    /// New in the folder, written over, or a folder pasted into: what to
    /// select.
    pub select: Vec<PathBuf>,
    /// Folders that were there and that something went into: what is in
    /// them is read again.
    pub into: Vec<PathBuf>,
}

/// What changed in `dir` since `before`. `names`: what was to go there –
/// an entry of such a name that was there already counts if it changed (a
/// file written over), and a folder always (it was merged with the one
/// pasted; what changed in it does not show on the folder itself).
pub fn since(dir: &Path, before: &Entries, names: &[OsString]) -> Landed {
    let key = |name: &OsString| name.to_string_lossy().to_lowercase();
    let names: HashSet<String> = names.iter().map(key).collect();
    let mut landed = Landed::default();
    for (name, now) in Entries::of(dir).0 {
        let was = before.0.get(&name);
        let path = dir.join(&name);
        match was {
            None => landed.select.push(path),
            Some(was) if names.contains(&key(&name)) => {
                if now.0 && was.0 {
                    landed.into.push(path.clone());
                    landed.select.push(path);
                } else if now != *was {
                    landed.select.push(path);
                }
            }
            Some(_) => {}
        }
    }
    landed.select.sort();
    landed.into.sort();
    landed
}

#[cfg(test)]
mod tests {
    use super::{Entries, since};
    use std::ffi::OsString;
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
        let landed = since(&dir, &before, &names);

        let select: Vec<_> = landed.select.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(select, ["Neuer Ordner", "Ordner", "ersetzt.txt", "neu (2).txt", "neu.txt"]);
        assert_eq!(landed.into, [dir.join("Ordner")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder that cannot be read: nothing landed, nothing to read again.
    #[test]
    fn a_folder_that_is_gone() {
        let gone = std::env::temp_dir().join(format!("platzwart-landed-gone-{}", std::process::id()));
        let before = Entries::of(&gone);
        assert_eq!(since(&gone, &before, &[OsString::from("a")]), super::Landed::default());
    }
}
