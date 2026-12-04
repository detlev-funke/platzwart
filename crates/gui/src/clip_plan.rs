//! Copying and cutting while exclusions or a search hide something: only
//! what is shown goes along. On Ctrl+C / Ctrl+X Platzwart notes what that
//! is – the same plan as for deleting (see `trash_dialog::plan`): entries
//! with nothing hidden in them whole, of the others what is shown. Pasting
//! in Platzwart then copies or moves just that, in the same layout of
//! folders. (Explorer, pasting the same clipboard, takes the folders whole.)

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use platzwart_core::{NodeId, TreeView};

/// What was noted for the entries put on the clipboard.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    /// What is on the clipboard: the entries selected.
    pub sources: Vec<PathBuf>,
    /// What goes: each entry shown, with its path below the folder its
    /// selected entry is in.
    pub entries: Vec<(PathBuf, PathBuf)>,
    /// Files and bytes that go.
    pub files: u64,
    pub bytes: u64,
    /// Files and bytes hidden, which stay behind.
    pub kept_files: u64,
    pub kept_bytes: u64,
}

impl Clip {
    /// Whether the clipboard still holds what was noted.
    pub fn is_on(&self, clipboard: &[PathBuf]) -> bool {
        let noted: HashSet<&PathBuf> = self.sources.iter().collect();
        clipboard.len() == self.sources.len() && clipboard.iter().all(|p| noted.contains(p))
    }

    /// Each entry with its new path in `dest`.
    pub fn pairs(&self, dest: &Path) -> Vec<(PathBuf, PathBuf)> {
        self.entries.iter().map(|(source, below)| (source.clone(), dest.join(below))).collect()
    }
}

/// What copying `targets` takes along.
#[derive(Clone, Debug, PartialEq)]
pub enum Noted {
    /// Everything: nothing in them is hidden.
    All,
    /// Only what is shown.
    Shown(Clip),
    /// Nothing: what is in them is hidden.
    Nothing,
    /// A folder among them is not read completely yet: what is hidden in it
    /// is not known.
    Unread,
}

/// What of `targets` is shown (`hits`: the matches of a search; `filtering`:
/// exclusions or a search are active).
pub fn note(tree: &TreeView, targets: &[NodeId], hits: Option<&HashSet<NodeId>>, filtering: bool) -> Noted {
    // Drives are copied as they are.
    if !filtering || targets.iter().any(|&t| tree.node(t).parent == tree.root()) {
        return Noted::All;
    }
    let plan = crate::trash_dialog::plan(tree, targets, hits, filtering);
    if !plan.complete {
        return Noted::Unread;
    }
    if plan.kept_files == 0 {
        return Noted::All;
    }
    if plan.entries.is_empty() {
        return Noted::Nothing;
    }
    let tops: Vec<PathBuf> = targets.iter().map(|&t| tree.path(t)).collect();
    let entries = plan
        .entries
        .iter()
        .filter_map(|&entry| {
            let path = tree.path(entry);
            let top = tops.iter().find(|top| path.starts_with(top))?;
            let below = path.strip_prefix(top.parent()?).ok()?.to_path_buf();
            Some((path, below))
        })
        .collect();
    Noted::Shown(Clip { sources: tops, entries, files: plan.files, bytes: plan.bytes, kept_files: plan.kept_files, kept_bytes: plan.kept_bytes })
}

/// Where the copies of `sources` (the entries on the clipboard) land in
/// `dest`, as far as they are new there: undoing removes these. A folder
/// that is new goes whole; into one there already only `pairs` went.
pub fn copies(sources: &[PathBuf], pairs: &[(PathBuf, PathBuf)], dest: &Path) -> Vec<PathBuf> {
    let new_tops: Vec<PathBuf> =
        sources.iter().filter_map(|s| s.file_name()).map(|name| dest.join(name)).filter(|top| !top.exists()).collect();
    let inside = pairs.iter().map(|(_, to)| to).filter(|to| !new_tops.iter().any(|top| to.starts_with(top))).cloned();
    new_tops.iter().cloned().chain(inside).collect()
}

#[cfg(test)]
mod tests {
    use super::{Noted, copies, note};
    use platzwart_core::search::Exclusions;
    use platzwart_core::{FsTree, NodeId, TreeView};
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    /// `a/{shown.txt, hidden.log, sub/x.txt, logs/y.log}` and `b.txt`,
    /// read into a tree (the files are gone again).
    fn sample() -> (FsTree, PathBuf) {
        let root = std::env::temp_dir().join(format!("platzwart-clip-plan-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, size) in [("a/shown.txt", 10), ("a/hidden.log", 20), ("a/sub/x.txt", 1), ("a/logs/y.log", 2), ("b.txt", 5)] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0u8; size]).unwrap();
        }
        let tree = platzwart_core::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        (tree, root)
    }

    /// With `*.log` excluded, of folder `a` the shown entries go, laid out
    /// below its parent; whole where nothing in them is hidden.
    #[test]
    fn only_what_is_shown() {
        let (mut tree, root) = sample();
        let at = |tree: &TreeView, p: &str| -> NodeId { tree.find_path(&root.join(p)).unwrap() };
        let (a, b, logs, shown, x) = (at(&tree.view(1), "a"), at(&tree.view(1), "b.txt"), at(&tree.view(1), "a/logs"), at(&tree.view(1), "a/shown.txt"), at(&tree.view(1), "a/sub/x.txt"));
        assert_eq!(note(&tree.view(1), &[a, b], None, false), Noted::All, "nothing filtered");
        tree.set_exclusions(1, Some(&Exclusions { extensions: vec!["log".into()], ..Default::default() }));

        let Noted::Shown(clip) = note(&tree.view(1), &[a, b], None, true) else { panic!("only what is shown") };
        let mut below: Vec<String> = clip.entries.iter().map(|(_, b)| b.to_string_lossy().replace('\\', "/")).collect();
        below.sort();
        assert_eq!(below, ["a/shown.txt", "a/sub", "b.txt"]);
        assert_eq!((clip.kept_files, clip.kept_bytes), (2, 22));
        assert!(clip.entries.iter().all(|(source, below)| source.ends_with(below)));
        assert!(clip.is_on(&[root.join("b.txt"), root.join("a")]));
        assert!(!clip.is_on(&[root.join("a")]));
        let dest = Path::new("Z:/Ziel");
        assert!(clip.pairs(dest).iter().any(|(s, d)| s == &root.join("a").join("sub") && d == &dest.join("a").join("sub")));

        // Nothing shown in it, nothing to copy; a file shown goes as it is.
        assert_eq!(note(&tree.view(1), &[logs], None, true), Noted::Nothing);
        assert_eq!(note(&tree.view(1), &[shown], None, true), Noted::All);
        // During a search only the matches go (a folder holding nothing but
        // matches, whole).
        let hits: HashSet<_> = [x].into();
        let Noted::Shown(clip) = note(&tree.view(1), &[a], Some(&hits), true) else { panic!("the match") };
        assert_eq!(clip.entries.iter().map(|(_, b)| b.clone()).collect::<Vec<_>>(), [Path::new("a").join("sub")]);
    }

    /// A folder new in the destination is undone whole; into one that was
    /// there already, only what went in.
    #[test]
    fn what_undo_removes() {
        let dest = std::env::temp_dir().join(format!("platzwart-copies-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(dest.join("old")).unwrap();
        let sources = [PathBuf::from("Q:/quelle/neu"), PathBuf::from("Q:/quelle/old")];
        let pairs = [
            (PathBuf::from("Q:/quelle/neu/a.txt"), dest.join("neu").join("a.txt")),
            (PathBuf::from("Q:/quelle/old/b.txt"), dest.join("old").join("b.txt")),
        ];
        assert_eq!(copies(&sources, &pairs, &dest), [dest.join("neu"), dest.join("old").join("b.txt")]);
        std::fs::remove_dir_all(&dest).unwrap();
    }
}
