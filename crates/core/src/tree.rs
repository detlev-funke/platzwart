//! A compact file-system index that grows while a scan runs.
//!
//! All nodes live in one `Vec`, all names in one `String`. A directory's
//! children are stored next to each other, so they are simply the range
//! `first_child..first_child + child_count`. That keeps millions of entries at
//! roughly 60 bytes each.
//!
//! The scanner never touches the tree. It sends one [`Listing`] per directory,
//! and the owner of the tree [`apply`](FsTree::apply)s them, which adds the
//! entries and adds their sizes to every ancestor. So the tree can be shown at
//! any moment, with sizes that grow until each directory is complete.
//!
//! Node 0 is a virtual root ("This PC") whose children are the scanned
//! drives or folders.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::scan::Listing;

pub type NodeId = u32;

/// Identifies a directory between scanner and tree, before it has a node.
pub type DirToken = u32;

/// Marks "no node" (the parent of the root, or an unknown token).
pub const NO_NODE: NodeId = NodeId::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
    /// Symbolic link, junction or other reparse point. Never followed.
    Link,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirState {
    /// Found, but its contents have not arrived yet.
    Pending,
    /// Its own entries are known; some subdirectory is still being scanned.
    Listed,
    /// Everything below it is known. Files are always complete.
    Complete,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: NodeId,
    pub first_child: NodeId,
    pub child_count: u32,
    name_offset: u32,
    name_len: u32,
    pub kind: NodeKind,
    pub state: DirState,
    /// The directory, or something below it, could not be read completely.
    pub has_errors: bool,
    /// Deleted after the scan; views skip it.
    pub removed: bool,
    /// Left out by the exclusions (itself or a folder above it); views
    /// skip it and it counts for nothing in the totals.
    pub hidden: bool,
    /// A folder with a `.git` entry: a Git repository (or a worktree or
    /// submodule of one).
    pub repository: bool,
    /// Logical size in bytes; for a directory the sum of everything below it
    /// that the exclusions leave visible.
    pub size: u64,
    /// Number of files below a directory (0 for files).
    pub files: u64,
    /// Number of directories below a directory (0 for files).
    pub dirs: u64,
    /// Last modification, seconds since 1970 (UTC); 0 if unknown.
    pub modified: i64,
    /// Creation, seconds since 1970 (UTC); 0 if unknown.
    pub created: i64,
    /// Newest modification of the entry or anything below it; 0 if unknown.
    pub newest: i64,
    /// Subdirectories not yet complete.
    pending_subdirs: u32,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.kind == NodeKind::Dir
    }

    pub fn is_complete(&self) -> bool {
        self.state == DirState::Complete
    }

    pub fn children(&self) -> Range<NodeId> {
        self.first_child..self.first_child + self.child_count
    }
}

#[derive(Debug)]
pub struct FsTree {
    nodes: Vec<Node>,
    names: String,
    /// Display names of the top-level entries (drive labels).
    labels: Vec<String>,
    /// Node of each directory token; `NO_NODE` until its parent's listing arrived.
    tokens: Vec<NodeId>,
    /// Hands out tokens; shared with every scanner feeding this tree.
    next_token: Arc<AtomicU32>,
    /// Folders scans of this tree skip.
    excluded: Arc<Vec<PathBuf>>,
    /// What the views leave out; sizes and counts are without it.
    filter: Option<crate::search::ExclusionMatcher>,
    /// Entries that could not be read so far.
    pub errors: u64,
    version: u64,
    /// Like `version`, but only for changes of which entries exist (not of
    /// sizes): lists need to be rebuilt only then.
    structure: u64,
}

impl FsTree {
    /// A tree with the virtual root and one pending directory per scan root.
    /// Root `i` gets directory token `i`.
    pub fn new<'a>(roots: impl IntoIterator<Item = (&'a Path, &'a str)>) -> Self {
        let mut tree = Self {
            nodes: Vec::new(),
            names: String::new(),
            labels: Vec::new(),
            tokens: Vec::new(),
            next_token: Arc::new(AtomicU32::new(0)),
            excluded: Arc::new(Vec::new()),
            filter: None,
            errors: 0,
            version: 0,
            structure: 0,
        };
        tree.push(NO_NODE, "", NodeKind::Dir, 0, 0, 0);
        let first = tree.nodes.len() as NodeId;
        for (path, label) in roots {
            let id = tree.push(0, &path.to_string_lossy(), NodeKind::Dir, 0, 0, 0);
            tree.tokens.push(id);
            tree.labels.push(label.to_string());
        }
        let count = tree.nodes.len() as u32 - first;
        tree.next_token.store(count, Ordering::Relaxed);
        let root = &mut tree.nodes[0];
        root.first_child = first;
        root.child_count = count;
        root.pending_subdirs = count;
        root.state = if count == 0 { DirState::Complete } else { DirState::Listed };
        tree
    }

    fn push(&mut self, parent: NodeId, name: &str, kind: NodeKind, size: u64, modified: i64, created: i64) -> NodeId {
        let id = NodeId::try_from(self.nodes.len()).expect("more than 4 billion entries");
        let name_offset = u32::try_from(self.names.len()).expect("name pool exceeds 4 GiB");
        self.names.push_str(name);
        self.nodes.push(Node {
            parent,
            first_child: 0,
            child_count: 0,
            name_offset,
            name_len: name.len() as u32,
            kind,
            state: if kind == NodeKind::Dir { DirState::Pending } else { DirState::Complete },
            has_errors: false,
            removed: false,
            hidden: false,
            repository: false,
            size,
            files: 0,
            dirs: 0,
            modified,
            created,
            newest: modified,
            pending_subdirs: 0,
        });
        id
    }

    /// Add one directory's entries. Listings for unknown or already listed
    /// directories are ignored.
    pub fn apply(&mut self, listing: Listing) {
        let Some(&id) = self.tokens.get(listing.token as usize) else { return };
        if id == NO_NODE || self.nodes[id as usize].state != DirState::Pending {
            return;
        }
        if self.ancestors_and_self(id).any(|a| self.nodes[a as usize].removed) {
            return;
        }

        let first = self.nodes.len() as NodeId;
        let count = listing.entries.len() as u32;
        let parent_hidden = self.nodes[id as usize].hidden;
        // Sizes and counts only include entries the exclusions leave visible.
        let (mut bytes, mut files, mut visible_dirs, mut subdirs) = (0u64, 0u64, 0u64, 0u32);
        let mut repository = false;
        for entry in listing.entries {
            repository |= entry.name == ".git";
            let is_dir = entry.kind == NodeKind::Dir;
            let hidden = parent_hidden
                || self.filter.as_ref().is_some_and(|f| f.excludes(&entry.name, is_dir, entry.size));
            let child = self.push(id, &entry.name, entry.kind, entry.size, entry.modified, entry.created);
            self.nodes[child as usize].hidden = hidden;
            match entry.subdir {
                Some(token) => {
                    let ix = token as usize;
                    if self.tokens.len() <= ix {
                        self.tokens.resize(ix + 1, NO_NODE);
                    }
                    self.tokens[ix] = child;
                    subdirs += 1;
                    visible_dirs += u64::from(!hidden);
                }
                None if hidden => {}
                None => {
                    bytes += entry.size;
                    files += u64::from(entry.kind == NodeKind::File);
                }
            }
        }

        let node = &mut self.nodes[id as usize];
        node.first_child = first;
        node.child_count = count;
        node.state = DirState::Listed;
        node.pending_subdirs = subdirs;
        node.repository = repository;
        let dirs = visible_dirs;

        // The newest change below spreads up while it is newer than what the
        // ancestors already know (an ancestor is never older than its child).
        let newest = self.nodes[first as usize..].iter().map(|n| n.newest).max().unwrap_or(0);
        let mut ancestor = id;
        while ancestor != NO_NODE && self.nodes[ancestor as usize].newest < newest {
            self.nodes[ancestor as usize].newest = newest;
            ancestor = self.nodes[ancestor as usize].parent;
        }

        let failed = listing.errors > 0;
        self.errors += u64::from(listing.errors);
        // A hidden folder counts for nothing above it.
        let mut ancestor = if parent_hidden { NO_NODE } else { id };
        while ancestor != NO_NODE {
            let n = &mut self.nodes[ancestor as usize];
            n.size += bytes;
            n.files += files;
            n.dirs += dirs;
            n.has_errors |= failed;
            ancestor = n.parent;
        }

        if subdirs == 0 {
            self.complete(id);
        }
        self.version += 1;
        self.structure += 1;
    }

    /// Hide what `exclusions` leave out, and count sizes, files and folders
    /// without it; `None` (or empty exclusions) shows everything. Entries
    /// arriving later are filtered as they come.
    pub fn set_exclusions(&mut self, exclusions: Option<&crate::search::Exclusions>) {
        let filter = exclusions.map(|e| e.matcher()).filter(|m| !m.is_empty());
        if filter == self.filter {
            return;
        }
        self.filter = filter;
        self.recount();
        self.version += 1;
        self.structure += 1;
    }

    /// Recompute hidden flags and all directory totals from the leaves.
    /// Parents always come before their children in the arena, so one pass
    /// forward (hiding) and one backward (summing) are enough.
    fn recount(&mut self) {
        let Self { nodes, names, filter, .. } = self;
        for i in 0..nodes.len() {
            let parent = nodes[i].parent;
            let top_level = parent == NO_NODE || parent == 0;
            let hidden = !top_level
                && (nodes[parent as usize].hidden
                    || filter.as_ref().is_some_and(|f| {
                        let n = &nodes[i];
                        let start = n.name_offset as usize;
                        let name = &names[start..start + n.name_len as usize];
                        f.excludes_node(i as NodeId, name, n.is_dir(), n.size)
                    }));
            let node = &mut nodes[i];
            node.hidden = hidden;
            if node.is_dir() {
                node.size = 0;
                node.files = 0;
                node.dirs = 0;
            }
        }
        for i in (1..nodes.len()).rev() {
            let node = &nodes[i];
            if node.removed || node.hidden {
                continue;
            }
            let (size, files, dirs) = match node.kind {
                // Drives are not counted as folders of the virtual root.
                NodeKind::Dir => (node.size, node.files, node.dirs + u64::from(node.parent != 0)),
                NodeKind::File => (node.size, 1, 0),
                NodeKind::Link => (0, 0, 0),
            };
            let parent = node.parent as usize;
            let parent = &mut nodes[parent];
            parent.size += size;
            parent.files += files;
            parent.dirs += dirs;
        }
    }

    /// Mark `id` complete and every ancestor whose last open subdirectory it was.
    fn complete(&mut self, mut id: NodeId) {
        loop {
            self.nodes[id as usize].state = DirState::Complete;
            let parent = self.nodes[id as usize].parent;
            if parent == NO_NODE {
                return;
            }
            let p = &mut self.nodes[parent as usize];
            p.pending_subdirs -= 1;
            if p.pending_subdirs > 0 || p.state != DirState::Listed {
                return;
            }
            id = parent;
        }
    }

    /// After a delete on disk: hide `id` and take its size out of every ancestor.
    pub fn remove(&mut self, id: NodeId) {
        if id == 0 || self.nodes[id as usize].removed {
            return;
        }
        let node = &mut self.nodes[id as usize];
        node.removed = true;
        let is_dir = node.is_dir();
        let size = node.size;
        let files = node.files + u64::from(node.kind == NodeKind::File);
        let dirs = node.dirs + u64::from(is_dir);
        // A hidden entry was never counted.
        let mut ancestor = if node.hidden { NO_NODE } else { node.parent };
        while ancestor != NO_NODE {
            let n = &mut self.nodes[ancestor as usize];
            n.size = n.size.saturating_sub(size);
            n.files = n.files.saturating_sub(files);
            n.dirs = n.dirs.saturating_sub(dirs);
            ancestor = n.parent;
        }
        // A directory still being scanned will never finish now; let its
        // parent stop waiting for it.
        if is_dir && !self.nodes[id as usize].is_complete() {
            self.complete(id);
        }
        self.version += 1;
        self.structure += 1;
    }

    /// A file changed outside the app: its new size and time. The totals
    /// above it follow.
    pub fn update_file(&mut self, id: NodeId, size: u64, modified: i64) {
        let node = &mut self.nodes[id as usize];
        if node.kind != NodeKind::File || node.removed || (node.size == size && node.modified == modified) {
            return;
        }
        let old = node.size;
        node.size = size;
        node.modified = modified;
        node.newest = modified;
        let (hidden, parent) = (node.hidden, node.parent);
        // A hidden entry was never counted.
        let mut ancestor = if hidden { NO_NODE } else { parent };
        while ancestor != NO_NODE {
            let n = &mut self.nodes[ancestor as usize];
            n.size = n.size.saturating_sub(old) + size;
            ancestor = n.parent;
        }
        let mut ancestor = parent;
        while ancestor != NO_NODE && self.nodes[ancestor as usize].newest < modified {
            self.nodes[ancestor as usize].newest = modified;
            ancestor = self.nodes[ancestor as usize].parent;
        }
        self.version += 1;
    }

    pub(crate) fn token_counter(&self) -> Arc<AtomicU32> {
        self.next_token.clone()
    }

    pub(crate) fn excluded(&self) -> Arc<Vec<PathBuf>> {
        self.excluded.clone()
    }

    pub(crate) fn set_excluded(&mut self, excluded: Vec<PathBuf>) {
        self.excluded = Arc::new(excluded);
    }

    /// Forget what is known below the complete directory `id` so it can be
    /// scanned again, and return the token its new listing must carry.
    /// Returns `None` for files and for directories still being scanned.
    pub fn reset_dir(&mut self, id: NodeId) -> Option<DirToken> {
        let node = &self.nodes[id as usize];
        if !node.is_dir() || !node.is_complete() || node.removed || id == 0 {
            return None;
        }
        let (size, files, dirs) = (node.size, node.files, node.dirs);
        for child in node.children() {
            self.nodes[child as usize].removed = true;
        }
        for ancestor in self.ancestors_and_self(id).collect::<Vec<_>>() {
            let n = &mut self.nodes[ancestor as usize];
            n.size = n.size.saturating_sub(size);
            n.files = n.files.saturating_sub(files);
            n.dirs = n.dirs.saturating_sub(dirs);
        }
        let node = &mut self.nodes[id as usize];
        node.first_child = 0;
        node.child_count = 0;
        node.has_errors = false;
        node.repository = false;
        node.state = DirState::Pending;

        // Every ancestor that was complete waits for this directory again.
        let mut child = id;
        loop {
            let parent = self.nodes[child as usize].parent;
            if parent == NO_NODE {
                break;
            }
            let p = &mut self.nodes[parent as usize];
            p.pending_subdirs += 1;
            if p.state != DirState::Complete {
                break;
            }
            p.state = DirState::Listed;
            child = parent;
        }

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let ix = token as usize;
        if self.tokens.len() <= ix {
            self.tokens.resize(ix + 1, NO_NODE);
        }
        self.tokens[ix] = id;
        self.version += 1;
        self.structure += 1;
        Some(token)
    }

    /// After a rename on disk: give `id` its new name.
    pub fn rename(&mut self, id: NodeId, new_name: &str) {
        let name_offset = u32::try_from(self.names.len()).expect("name pool exceeds 4 GiB");
        self.names.push_str(new_name);
        let node = &mut self.nodes[id as usize];
        node.name_offset = name_offset;
        node.name_len = new_name.len() as u32;
        self.version += 1;
        self.structure += 1;
    }

    /// `id`, its parent, and so on up to the virtual root.
    pub fn ancestors_and_self(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors((id != NO_NODE).then_some(id), |&a| {
            let parent = self.nodes[a as usize].parent;
            (parent != NO_NODE).then_some(parent)
        })
    }

    /// Children that have not been removed or hidden by the exclusions.
    pub fn live_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.node(id).children().filter(|&c| {
            let n = &self.nodes[c as usize];
            !n.removed && !n.hidden
        })
    }

    /// The virtual root above all scanned drives or folders.
    pub fn root(&self) -> NodeId {
        0
    }

    /// Changes with every applied listing; cheap way to see if the tree grew.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Changes when entries appear, go, are renamed or hidden – not when only
    /// a size changes (see [`FsTree::update_file`]).
    pub fn structure_version(&self) -> u64 {
        self.structure
    }

    pub fn is_complete(&self) -> bool {
        self.nodes[0].is_complete()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    /// The name as on disk. For a top-level entry this is its full path.
    pub fn name(&self, id: NodeId) -> &str {
        let node = &self.nodes[id as usize];
        let start = node.name_offset as usize;
        &self.names[start..start + node.name_len as usize]
    }

    /// The name to show: drive labels for top-level entries.
    pub fn display_name(&self, id: NodeId) -> &str {
        if id == 0 {
            return if cfg!(windows) { "This PC" } else { "Computer" };
        }
        let top = self.nodes[0].first_child;
        match id.checked_sub(top) {
            Some(i) if (i as usize) < self.labels.len() => &self.labels[i as usize],
            _ => self.name(id),
        }
    }

    /// Full path of a node. The virtual root has an empty path.
    pub fn path(&self, id: NodeId) -> PathBuf {
        let mut parts = Vec::new();
        let mut current = id;
        while current != NO_NODE && current != 0 {
            parts.push(self.name(current));
            current = self.node(current).parent;
        }
        parts.iter().rev().collect()
    }

    /// Share of the parent's size, between 0.0 and 1.0. The root is 1.0.
    pub fn share_of_parent(&self, id: NodeId) -> f64 {
        let node = self.node(id);
        if node.parent == NO_NODE {
            return 1.0;
        }
        let parent_size = self.node(node.parent).size;
        if parent_size == 0 {
            0.0
        } else {
            node.size as f64 / parent_size as f64
        }
    }

    /// The node for a path, if that part of the tree has been listed already.
    /// Compares case-insensitively on Windows and macOS.
    pub fn find_path(&self, path: &Path) -> Option<NodeId> {
        let (mut id, rest) = self
            .node(0)
            .children()
            .filter_map(|top| strip_prefix(path, Path::new(self.name(top))).map(|r| (top, r)))
            .min_by_key(|(_, rest)| rest.len())?;
        for part in rest {
            id = self.live_children(id).find(|&c| names_equal(self.name(c), &part))?;
        }
        Some(id)
    }
}

/// Components of `path` below `prefix`, or `None` if `prefix` does not match.
fn strip_prefix(path: &Path, prefix: &Path) -> Option<Vec<String>> {
    let mut parts = path.components();
    for prefix_part in prefix.components() {
        let part = parts.next()?;
        if !names_equal(&prefix_part.as_os_str().to_string_lossy(), &part.as_os_str().to_string_lossy()) {
            return None;
        }
    }
    Some(parts.map(|c| c.as_os_str().to_string_lossy().into_owned()).collect())
}

fn names_equal(a: &str, b: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Entry;

    fn file(name: &str, size: u64) -> Entry {
        Entry { name: name.into(), kind: NodeKind::File, size, modified: 0, created: 0, subdir: None }
    }

    fn dir(name: &str, token: DirToken) -> Entry {
        Entry { name: name.into(), kind: NodeKind::Dir, size: 0, modified: 0, created: 0, subdir: Some(token) }
    }

    #[test]
    fn grows_and_completes_in_any_order() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        assert_eq!(tree.display_name(1), "System");
        assert!(!tree.is_complete());

        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), dir("b", 2), file("f", 10)], errors: 0 });
        assert_eq!(tree.node(0).size, 10);
        assert_eq!(tree.node(1).state, DirState::Listed);

        // b before a: order across directories does not matter.
        tree.apply(Listing { token: 2, entries: vec![file("g", 5)], errors: 1 });
        let b = tree.find_path(&Path::new(root_path).join("B")).unwrap();
        assert!(tree.node(b).is_complete());
        assert!(tree.node(b).has_errors);
        assert!(!tree.is_complete());

        tree.apply(Listing { token: 1, entries: vec![dir("deep", 3)], errors: 0 });
        tree.apply(Listing { token: 3, entries: vec![file("x", 100), file("y", 1)], errors: 0 });

        assert!(tree.is_complete());
        let r = tree.node(0);
        assert_eq!((r.size, r.files, r.dirs), (116, 4, 3));
        assert_eq!(tree.errors, 1);
        let deep = tree.find_path(&Path::new(root_path).join("a").join("deep")).unwrap();
        assert_eq!(tree.node(deep).size, 101);
        assert_eq!(tree.path(deep), Path::new(root_path).join("a").join("deep"));

        // A repeated listing is ignored.
        let version = tree.version();
        tree.apply(Listing { token: 3, entries: vec![file("z", 1)], errors: 0 });
        assert_eq!(tree.version(), version);

        // Rename and remove after the scan.
        let x = tree.find_path(&Path::new(root_path).join("a").join("deep").join("x")).unwrap();
        tree.rename(x, "renamed");
        assert_eq!(tree.name(x), "renamed");
        tree.remove(x);
        assert_eq!(tree.node(deep).size, 1);
        assert_eq!((tree.node(0).size, tree.node(0).files), (16, 3));
        assert!(tree.live_children(deep).all(|c| c != x));
    }

    /// A folder with a `.git` entry (folder, or file for worktrees) is a
    /// repository; reading it again finds out anew.
    #[test]
    fn marks_git_repositories() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("projekt", 1), dir("worktree", 2), dir("andere", 3)], errors: 0 });
        tree.apply(Listing { token: 1, entries: vec![dir(".git", 4), file("main.rs", 1)], errors: 0 });
        tree.apply(Listing { token: 2, entries: vec![file(".git", 1)], errors: 0 });
        tree.apply(Listing { token: 3, entries: vec![file("git.txt", 1)], errors: 0 });
        tree.apply(Listing { token: 4, entries: Vec::new(), errors: 0 });
        let find = |name: &str| tree.find_path(&Path::new(root_path).join(name)).unwrap();
        let (projekt, worktree, andere) = (find("projekt"), find("worktree"), find("andere"));
        assert!(tree.node(projekt).repository && tree.node(worktree).repository && !tree.node(andere).repository);
        assert!(!tree.node(1).repository);

        let token = tree.reset_dir(worktree).unwrap();
        assert!(!tree.node(worktree).repository);
        tree.apply(Listing { token, entries: vec![file("readme", 1)], errors: 0 });
        assert!(!tree.node(worktree).repository);
    }

    #[test]
    fn reset_dir_reopens_ancestors_and_accepts_a_new_listing() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), file("f", 10)], errors: 0 });
        tree.apply(Listing { token: 1, entries: vec![file("old", 5)], errors: 0 });
        assert!(tree.is_complete());
        let a = tree.find_path(&Path::new(root_path).join("a")).unwrap();

        let token = tree.reset_dir(a).unwrap();
        assert!(!tree.is_complete());
        assert_eq!(tree.node(0).size, 10);
        assert!(tree.find_path(&Path::new(root_path).join("a").join("old")).is_none());
        assert!(tree.reset_dir(a).is_none(), "already pending");

        tree.apply(Listing { token, entries: vec![file("new", 7), file("new2", 1)], errors: 0 });
        assert!(tree.is_complete());
        assert_eq!((tree.node(0).size, tree.node(0).files), (18, 3));
        assert!(tree.find_path(&Path::new(root_path).join("a").join("new")).is_some());
    }

    #[test]
    fn newest_change_spreads_to_ancestors() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        let at = |mut e: Entry, t: i64| {
            e.modified = t;
            e
        };
        tree.apply(Listing { token: 0, entries: vec![at(dir("a", 1), 100), at(file("f", 1), 500)], errors: 0 });
        tree.apply(Listing { token: 1, entries: vec![at(file("new", 1), 900), at(file("old", 1), 50)], errors: 0 });
        let a = tree.find_path(&Path::new(root_path).join("a")).unwrap();
        assert_eq!(tree.node(a).modified, 100);
        assert_eq!(tree.node(a).newest, 900);
        assert_eq!(tree.node(1).newest, 900);
        assert_eq!(tree.node(0).newest, 900);
        let f = tree.find_path(&Path::new(root_path).join("f")).unwrap();
        assert_eq!(tree.node(f).newest, 500);
    }

    #[test]
    fn exclusions_hide_entries_and_their_sizes() {
        use crate::search::Exclusions;
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let listings = || {
            vec![
                Listing { token: 0, entries: vec![dir("src", 1), dir("node_modules", 2), file("a.log", 50), file("b.txt", 5)], errors: 0 },
                Listing { token: 1, entries: vec![file("main.rs", 10), file("old.log", 7)], errors: 0 },
                Listing { token: 2, entries: vec![dir("deep", 3), file("x.js", 1000)], errors: 0 },
                Listing { token: 3, entries: vec![file("y.js", 2000)], errors: 0 },
            ]
        };
        let exclusions = Exclusions {
            extensions: vec!["log".into()],
            folders: vec!["node_modules".into()],
            ..Default::default()
        };
        let totals = |t: &FsTree| (t.node(0).size, t.node(0).files, t.node(0).dirs);

        // Filter set before the scan: entries are filtered as they arrive.
        let mut early = FsTree::new([(Path::new(root_path), "System")]);
        early.set_exclusions(Some(&exclusions));
        listings().into_iter().for_each(|l| early.apply(l));
        assert!(early.is_complete());
        assert_eq!(totals(&early), (15, 2, 1));

        // Filter set after the scan: recount gives the same.
        let mut late = FsTree::new([(Path::new(root_path), "System")]);
        listings().into_iter().for_each(|l| late.apply(l));
        assert_eq!(totals(&late), (3072, 6, 3));
        late.set_exclusions(Some(&exclusions));
        assert_eq!(totals(&late), (15, 2, 1));
        let names: Vec<_> = late.live_children(1).map(|c| late.name(c).to_string()).collect();
        assert_eq!(names, ["src", "b.txt"]);
        let src = late.find_path(&Path::new(root_path).join("src")).unwrap();
        assert_eq!(late.node(src).size, 10);
        assert!(late.find_path(&Path::new(root_path).join("node_modules")).is_none());

        // Removing a hidden entry changes nothing; a visible one is subtracted.
        let hidden_log = late.node(1).children().find(|&c| late.name(c) == "a.log").unwrap();
        late.remove(hidden_log);
        assert_eq!(totals(&late), (15, 2, 1));

        // Clearing the filter brings everything back.
        late.set_exclusions(None);
        assert_eq!(totals(&late), (3022, 5, 3));

        // A size range: only files from 100 bytes on count, in every folder.
        let sizes = Exclusions { min_size: Some(100), ..Default::default() };
        late.set_exclusions(Some(&sizes));
        assert_eq!(totals(&late), (3000, 2, 3));
        let node_modules = late.node(1).children().find(|&c| late.name(c) == "node_modules").unwrap();
        assert_eq!(late.node(node_modules).files, 2);
        let src = late.node(1).children().find(|&c| late.name(c) == "src").unwrap();
        assert_eq!(late.node(src).files, 0);
    }

    #[test]
    fn removing_a_pending_dir_lets_the_parent_complete() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), file("f", 10)], errors: 0 });
        let a = tree.find_path(&Path::new(root_path).join("a")).unwrap();
        tree.remove(a);
        assert!(tree.is_complete());
        // Its listing arriving later changes nothing.
        tree.apply(Listing { token: 1, entries: vec![file("late", 99)], errors: 0 });
        assert_eq!(tree.node(0).size, 10);
    }
}
