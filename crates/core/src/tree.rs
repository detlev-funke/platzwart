//! A compact file-system index that grows while a scan runs.
//!
//! Every entry – file, folder or link – has one row of 32 bytes in `rows`;
//! a folder has a second one of 28 bytes in `folders` with what only
//! folders need: where its children are, how many files and folders lie
//! below it, its newest change, how far its scan got. Most entries are
//! files, so an entry takes about 35 bytes plus its name. All names live in
//! one `String`. A directory's children are stored next to each other, so
//! they are simply the range `first_child..first_child + child_count`.
//!
//! The tables grow by a quarter at a time (not double, as `Vec` would, which
//! leaves up to half of it unused) and give back what is left over once the
//! scan is complete.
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

/// An entry as the views see it – a copy, put together from its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    pub parent: NodeId,
    pub first_child: NodeId,
    pub child_count: u32,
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

/// `Row::flags`: deleted after the scan.
const REMOVED: u8 = 1;
/// `Row::flags`: left out by the exclusions.
const HIDDEN: u8 = 2;
/// `Folder::flags`: something below could not be read.
const HAS_ERRORS: u8 = 1;
/// `Folder::flags`: holds a `.git` entry.
const REPOSITORY: u8 = 2;
/// `Row::folder` of files and links.
const NO_FOLDER: u32 = u32::MAX;

/// One per entry: 32 bytes.
#[derive(Clone, Copy, Debug)]
struct Row {
    parent: NodeId,
    name_offset: u32,
    /// Its row in `folders`; [`NO_FOLDER`] for files and links.
    folder: u32,
    name_len: u16,
    kind: NodeKind,
    /// [`REMOVED`], [`HIDDEN`].
    flags: u8,
    /// A file's size; a folder's total of what lies below it (and is not
    /// hidden).
    size: u64,
    /// Seconds since 1970 (UTC) – until 2106; 0 if unknown or earlier.
    modified: u32,
    created: u32,
}

impl Row {
    fn removed(&self) -> bool {
        self.flags & REMOVED != 0
    }

    fn hidden(&self) -> bool {
        self.flags & HIDDEN != 0
    }

    fn set(&mut self, flag: u8, on: bool) {
        if on {
            self.flags |= flag;
        } else {
            self.flags &= !flag;
        }
    }
}

/// What only a folder needs: 28 bytes.
#[derive(Clone, Copy, Debug)]
struct Folder {
    first_child: NodeId,
    child_count: u32,
    /// Subdirectories not yet complete.
    pending_subdirs: u32,
    /// Files and folders below it (that are not hidden). Fewer than there
    /// can be entries, so 32 bits are enough.
    files: u32,
    dirs: u32,
    /// Newest modification of anything below it, like `Row::modified`.
    newest: u32,
    state: DirState,
    /// [`HAS_ERRORS`], [`REPOSITORY`].
    flags: u8,
}

impl Folder {
    fn new(modified: u32) -> Self {
        Self { first_child: 0, child_count: 0, pending_subdirs: 0, files: 0, dirs: 0, newest: modified, state: DirState::Pending, flags: 0 }
    }

    fn children(&self) -> Range<NodeId> {
        self.first_child..self.first_child + self.child_count
    }
}

/// A time as stored: seconds since 1970 in 32 bits (until 2106); earlier
/// ones count as unknown.
fn stamp(seconds: i64) -> u32 {
    seconds.clamp(0, i64::from(u32::MAX)) as u32
}

/// A count as stored (see `Folder::files`).
fn narrow(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Room for `more` in `table`: a quarter more at a time, not twice as much.
fn grow<T>(table: &mut Vec<T>, more: usize) {
    if table.capacity() - table.len() < more {
        table.reserve_exact((table.len() / 4).max(more).max(1024));
    }
}

#[derive(Debug)]
pub struct FsTree {
    rows: Vec<Row>,
    folders: Vec<Folder>,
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
            rows: Vec::new(),
            folders: Vec::new(),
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
        let first = tree.rows.len() as NodeId;
        for (path, label) in roots {
            let id = tree.push(0, &path.to_string_lossy(), NodeKind::Dir, 0, 0, 0);
            tree.tokens.push(id);
            tree.labels.push(label.to_string());
        }
        let count = tree.rows.len() as u32 - first;
        tree.next_token.store(count, Ordering::Relaxed);
        let root = &mut tree.folders[0];
        root.first_child = first;
        root.child_count = count;
        root.pending_subdirs = count;
        root.state = if count == 0 { DirState::Complete } else { DirState::Listed };
        tree
    }

    fn push(&mut self, parent: NodeId, name: &str, kind: NodeKind, size: u64, modified: i64, created: i64) -> NodeId {
        let id = NodeId::try_from(self.rows.len()).expect("more than 4 billion entries");
        // A single name never comes near 64 KiB; a longer one is cut (at a
        // character's border).
        let mut len = name.len().min(usize::from(u16::MAX));
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        let name_offset = u32::try_from(self.names.len()).expect("name pool exceeds 4 GiB");
        if self.names.capacity() - self.names.len() < len {
            self.names.reserve_exact((self.names.len() / 4).max(len).max(64 * 1024));
        }
        self.names.push_str(&name[..len]);
        let modified = stamp(modified);
        let folder = if kind == NodeKind::Dir {
            grow(&mut self.folders, 1);
            self.folders.push(Folder::new(modified));
            (self.folders.len() - 1) as u32
        } else {
            NO_FOLDER
        };
        grow(&mut self.rows, 1);
        self.rows.push(Row { parent, name_offset, folder, name_len: len as u16, kind, flags: 0, size, modified, created: stamp(created) });
        id
    }

    fn row(&self, id: NodeId) -> &Row {
        &self.rows[id as usize]
    }

    /// The folder row of `id`, if it is a folder.
    fn folder(&self, id: NodeId) -> Option<&Folder> {
        self.folders.get(self.rows[id as usize].folder as usize)
    }

    /// The folder row of `id`, which must be a folder.
    fn folder_mut(&mut self, id: NodeId) -> &mut Folder {
        let ix = self.rows[id as usize].folder as usize;
        &mut self.folders[ix]
    }

    /// The newest change of `id` or anything below it.
    fn newest_of(&self, id: NodeId) -> u32 {
        self.folder(id).map_or(self.row(id).modified, |f| f.newest)
    }

    /// Add one directory's entries. Listings for unknown or already listed
    /// directories are ignored.
    pub fn apply(&mut self, listing: Listing) {
        let Some(&id) = self.tokens.get(listing.token as usize) else { return };
        if id == NO_NODE || self.folder(id).is_none_or(|f| f.state != DirState::Pending) {
            return;
        }
        if self.ancestors_and_self(id).any(|a| self.row(a).removed()) {
            return;
        }

        let first = self.rows.len() as NodeId;
        let count = listing.entries.len() as u32;
        grow(&mut self.rows, listing.entries.len());
        let parent_hidden = self.row(id).hidden();
        // Sizes and counts only include entries the exclusions leave visible.
        let (mut bytes, mut files, mut visible_dirs, mut subdirs) = (0u64, 0u64, 0u64, 0u32);
        let mut repository = false;
        let mut newest = 0u32;
        for entry in listing.entries {
            repository |= entry.name == ".git";
            let is_dir = entry.kind == NodeKind::Dir;
            let hidden = parent_hidden
                || self.filter.as_ref().is_some_and(|f| f.excludes(&entry.name, is_dir, entry.size));
            let child = self.push(id, &entry.name, entry.kind, entry.size, entry.modified, entry.created);
            self.rows[child as usize].set(HIDDEN, hidden);
            newest = newest.max(stamp(entry.modified));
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

        let folder = self.folder_mut(id);
        folder.first_child = first;
        folder.child_count = count;
        folder.state = DirState::Listed;
        folder.pending_subdirs = subdirs;
        if repository {
            folder.flags |= REPOSITORY;
        }

        // The newest change below spreads up while it is newer than what the
        // ancestors already know (an ancestor is never older than its child).
        let mut ancestor = id;
        while ancestor != NO_NODE && self.newest_of(ancestor) < newest {
            self.folder_mut(ancestor).newest = newest;
            ancestor = self.row(ancestor).parent;
        }

        let failed = listing.errors > 0;
        self.errors += u64::from(listing.errors);
        // A hidden folder counts for nothing above it.
        let mut ancestor = if parent_hidden { NO_NODE } else { id };
        while ancestor != NO_NODE {
            let row = &mut self.rows[ancestor as usize];
            row.size += bytes;
            let (folder, parent) = (row.folder as usize, row.parent);
            let f = &mut self.folders[folder];
            f.files = narrow(u64::from(f.files) + files);
            f.dirs = narrow(u64::from(f.dirs) + visible_dirs);
            if failed {
                f.flags |= HAS_ERRORS;
            }
            ancestor = parent;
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
        let Self { rows, folders, names, filter, .. } = self;
        for i in 0..rows.len() {
            let parent = rows[i].parent;
            let top_level = parent == NO_NODE || parent == 0;
            let hidden = !top_level
                && (rows[parent as usize].hidden()
                    || filter.as_ref().is_some_and(|f| {
                        let row = &rows[i];
                        let start = row.name_offset as usize;
                        let name = &names[start..start + usize::from(row.name_len)];
                        f.excludes_node(i as NodeId, name, row.kind == NodeKind::Dir, row.size)
                    }));
            let row = &mut rows[i];
            row.set(HIDDEN, hidden);
            if let Some(folder) = folders.get_mut(row.folder as usize) {
                row.size = 0;
                folder.files = 0;
                folder.dirs = 0;
            }
        }
        for i in (1..rows.len()).rev() {
            let row = rows[i];
            if row.removed() || row.hidden() {
                continue;
            }
            let (size, files, dirs) = match row.kind {
                // Drives are not counted as folders of the virtual root.
                NodeKind::Dir => {
                    let f = &folders[row.folder as usize];
                    (row.size, u64::from(f.files), u64::from(f.dirs) + u64::from(row.parent != 0))
                }
                NodeKind::File => (row.size, 1, 0),
                NodeKind::Link => (0, 0, 0),
            };
            let parent = &mut rows[row.parent as usize];
            parent.size += size;
            let f = &mut folders[parent.folder as usize];
            f.files = narrow(u64::from(f.files) + files);
            f.dirs = narrow(u64::from(f.dirs) + dirs);
        }
    }

    /// Mark `id` complete and every ancestor whose last open subdirectory it
    /// was. Once all is complete, the tables give back their spare room.
    fn complete(&mut self, mut id: NodeId) {
        loop {
            self.folder_mut(id).state = DirState::Complete;
            let parent = self.row(id).parent;
            if parent == NO_NODE {
                self.shrink();
                return;
            }
            let p = self.folder_mut(parent);
            p.pending_subdirs -= 1;
            if p.pending_subdirs > 0 || p.state != DirState::Listed {
                return;
            }
            id = parent;
        }
    }

    /// Give back the room the tables took for growing.
    fn shrink(&mut self) {
        self.rows.shrink_to_fit();
        self.folders.shrink_to_fit();
        self.names.shrink_to_fit();
        self.tokens.shrink_to_fit();
    }

    /// The totals `id` adds to its parent: size, files, folders.
    fn weight(&self, id: NodeId) -> (u64, u64, u64) {
        let row = self.row(id);
        match (row.kind, self.folder(id)) {
            (NodeKind::Dir, Some(f)) => (row.size, u64::from(f.files), u64::from(f.dirs) + 1),
            (NodeKind::File, _) => (row.size, 1, 0),
            _ => (row.size, 0, 0),
        }
    }

    /// Takes `size`, `files` and `dirs` off `from` and every folder above it.
    fn subtract(&mut self, from: NodeId, (size, files, dirs): (u64, u64, u64)) {
        let mut ancestor = from;
        while ancestor != NO_NODE {
            let row = &mut self.rows[ancestor as usize];
            row.size = row.size.saturating_sub(size);
            let (folder, parent) = (row.folder as usize, row.parent);
            let f = &mut self.folders[folder];
            f.files = f.files.saturating_sub(narrow(files));
            f.dirs = f.dirs.saturating_sub(narrow(dirs));
            ancestor = parent;
        }
    }

    /// After a delete on disk: hide `id` and take its size out of every ancestor.
    pub fn remove(&mut self, id: NodeId) {
        if id == 0 || self.row(id).removed() {
            return;
        }
        self.rows[id as usize].set(REMOVED, true);
        let row = *self.row(id);
        // A hidden entry was never counted.
        if !row.hidden() {
            self.subtract(row.parent, self.weight(id));
        }
        // A directory still being scanned will never finish now; let its
        // parent stop waiting for it.
        if self.folder(id).is_some_and(|f| f.state != DirState::Complete) {
            self.complete(id);
        }
        self.version += 1;
        self.structure += 1;
    }

    /// A file changed outside the app: its new size and time. The totals
    /// above it follow.
    pub fn update_file(&mut self, id: NodeId, size: u64, modified: i64) {
        let modified = stamp(modified);
        let row = &mut self.rows[id as usize];
        if row.kind != NodeKind::File || row.removed() || (row.size == size && row.modified == modified) {
            return;
        }
        let old = row.size;
        row.size = size;
        row.modified = modified;
        let (hidden, parent) = (row.hidden(), row.parent);
        // A hidden entry was never counted.
        let mut ancestor = if hidden { NO_NODE } else { parent };
        while ancestor != NO_NODE {
            let row = &mut self.rows[ancestor as usize];
            row.size = row.size.saturating_sub(old) + size;
            ancestor = row.parent;
        }
        let mut ancestor = parent;
        while ancestor != NO_NODE && self.newest_of(ancestor) < modified {
            self.folder_mut(ancestor).newest = modified;
            ancestor = self.row(ancestor).parent;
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
        let folder = *self.folder(id)?;
        if folder.state != DirState::Complete || self.row(id).removed() || id == 0 {
            return None;
        }
        // What lies below it goes – from it and from every folder above.
        let below = (self.row(id).size, u64::from(folder.files), u64::from(folder.dirs));
        for child in folder.children() {
            self.rows[child as usize].set(REMOVED, true);
        }
        self.subtract(id, below);
        let f = self.folder_mut(id);
        f.first_child = 0;
        f.child_count = 0;
        f.flags = 0;
        f.state = DirState::Pending;

        // Every ancestor that was complete waits for this directory again.
        let mut child = id;
        loop {
            let parent = self.row(child).parent;
            if parent == NO_NODE {
                break;
            }
            let p = self.folder_mut(parent);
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
        let len = new_name.len().min(usize::from(u16::MAX));
        let len = (0..=len).rev().find(|&l| new_name.is_char_boundary(l)).unwrap_or(0);
        self.names.push_str(&new_name[..len]);
        let row = &mut self.rows[id as usize];
        row.name_offset = name_offset;
        row.name_len = len as u16;
        self.version += 1;
        self.structure += 1;
    }

    /// `id`, its parent, and so on up to the virtual root.
    pub fn ancestors_and_self(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors((id != NO_NODE).then_some(id), |&a| {
            let parent = self.rows[a as usize].parent;
            (parent != NO_NODE).then_some(parent)
        })
    }

    /// Children that have not been removed or hidden by the exclusions.
    pub fn live_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let children = self.folder(id).map_or(0..0, Folder::children);
        children.filter(|&c| self.rows[c as usize].flags & (REMOVED | HIDDEN) == 0)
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
        self.folders[0].state == DirState::Complete
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.len() <= 1
    }

    /// The entry `id`, put together from its rows.
    pub fn node(&self, id: NodeId) -> Node {
        let row = self.row(id);
        let modified = i64::from(row.modified);
        let mut node = Node {
            parent: row.parent,
            first_child: 0,
            child_count: 0,
            kind: row.kind,
            state: DirState::Complete,
            has_errors: false,
            removed: row.removed(),
            hidden: row.hidden(),
            repository: false,
            size: row.size,
            files: 0,
            dirs: 0,
            modified,
            created: i64::from(row.created),
            newest: modified,
        };
        if let Some(f) = self.folder(id) {
            node.first_child = f.first_child;
            node.child_count = f.child_count;
            node.state = f.state;
            node.has_errors = f.flags & HAS_ERRORS != 0;
            node.repository = f.flags & REPOSITORY != 0;
            node.files = u64::from(f.files);
            node.dirs = u64::from(f.dirs);
            node.newest = i64::from(f.newest);
        }
        node
    }

    /// What the index holds on the heap: the room its tables have taken.
    pub fn heap_bytes(&self) -> usize {
        self.rows.capacity() * std::mem::size_of::<Row>()
            + self.folders.capacity() * std::mem::size_of::<Folder>()
            + self.names.capacity()
            + self.tokens.capacity() * std::mem::size_of::<NodeId>()
            + self.labels.iter().map(String::capacity).sum::<usize>()
    }

    /// The name as on disk. For a top-level entry this is its full path.
    pub fn name(&self, id: NodeId) -> &str {
        let row = self.row(id);
        let start = row.name_offset as usize;
        &self.names[start..start + usize::from(row.name_len)]
    }

    /// The name to show: drive labels for top-level entries.
    pub fn display_name(&self, id: NodeId) -> &str {
        if id == 0 {
            return if cfg!(windows) { "This PC" } else { "Computer" };
        }
        let top = self.folders[0].first_child;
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
            current = self.row(current).parent;
        }
        parts.iter().rev().collect()
    }

    /// Share of the parent's size, between 0.0 and 1.0. The root is 1.0.
    pub fn share_of_parent(&self, id: NodeId) -> f64 {
        let row = self.row(id);
        if row.parent == NO_NODE {
            return 1.0;
        }
        let parent_size = self.row(row.parent).size;
        if parent_size == 0 { 0.0 } else { row.size as f64 / parent_size as f64 }
    }

    /// The node for a path, if that part of the tree has been listed already.
    /// Compares case-insensitively on Windows and macOS.
    pub fn find_path(&self, path: &Path) -> Option<NodeId> {
        let (mut id, rest) = self.folders[0]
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

    /// A file takes one row of 32 bytes, a folder another 28 bytes on top;
    /// once the scan is complete the tables hold no spare room.
    #[test]
    fn rows_stay_small() {
        assert_eq!(std::mem::size_of::<Row>(), 32);
        assert!(std::mem::size_of::<Folder>() <= 28, "{}", std::mem::size_of::<Folder>());

        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        let mut entries = vec![dir("a", 1)];
        entries.extend((0..5000).map(|i| file(&format!("datei-{i}.txt"), i)));
        tree.apply(Listing { token: 0, entries, errors: 0 });
        tree.apply(Listing { token: 1, entries: vec![file("x", 1)], errors: 0 });
        assert!(tree.is_complete());
        assert_eq!(tree.rows.capacity(), tree.rows.len(), "given back");
        assert_eq!(tree.names.capacity(), tree.names.len());
        let per_entry = tree.heap_bytes() as f64 / tree.len() as f64;
        assert!(per_entry < 48.0, "{per_entry} bytes per entry");
    }

    /// Times are kept in 32 bits: from 1970 to 2106; earlier ones count as
    /// unknown. A file is its own newest change.
    #[test]
    fn times_in_32_bits() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        let at = |mut e: Entry, modified: i64, created: i64| {
            e.modified = modified;
            e.created = created;
            e
        };
        tree.apply(Listing { token: 0, entries: vec![at(file("alt", 1), -5, -1), at(file("fern", 1), i64::MAX, 1_700_000_000)], errors: 0 });
        let (alt, fern) = (2, 3);
        assert_eq!((tree.node(alt).modified, tree.node(alt).created), (0, 0));
        assert_eq!((tree.node(fern).modified, tree.node(fern).created), (i64::from(u32::MAX), 1_700_000_000));
        assert_eq!(tree.node(fern).newest, tree.node(fern).modified);
        tree.update_file(alt, 7, 1_800_000_000);
        assert_eq!((tree.node(alt).size, tree.node(alt).newest), (7, 1_800_000_000));
        assert_eq!(tree.node(0).size, 8);
    }
}
