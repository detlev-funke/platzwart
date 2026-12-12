//! A compact file-system index that grows while a scan runs.
//!
//! Every entry – file, folder or link – has one row of 40 bytes in `rows`;
//! a folder has a second one of 20 bytes in `folders` with what only
//! folders need: where its children are, its newest change, how far its
//! scan got. Most entries are files, so an entry takes about 43 bytes plus
//! its name. All names live in one `String`. A directory's children are
//! stored next to each other, so they are simply the range
//! `first_child..first_child + child_count`.
//!
//! What a folder holds in total – bytes, files, folders – depends on what
//! is left out, and every window leaves out what its own exclusions say.
//! So the totals live in lenses: [`ALL`] counts everything; a window with
//! exclusions has a lens of its own with one bit per entry ("left out") and
//! its own totals per folder (24 bytes each). Windows without exclusions
//! share [`ALL`]. A window reads the tree through a [`TreeView`] – its lens
//! applied.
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
//!
//! Some folders are read only when opened ([`FsTree::list_on_demand`]):
//! network drives (then whole, like any drive) and everything in the
//! network (see [`crate::network`]), where only the folders opened are
//! read, one level at a time ("shallow"). Until then such a folder is
//! pending, but nobody waits for it: the folder above it can be complete.

use std::collections::{HashMap, VecDeque};
use std::ops::{Deref, Range};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::scan::{Entry, Listing};
use crate::network::{NETWORK, UncPath};
use crate::search::{ExclusionMatcher, Exclusions};

/// An entry's index in the [`FsTree`]; node 0 is the virtual root.
pub type NodeId = u32;

/// Identifies a directory between scanner and tree, before it has a node.
pub type DirToken = u32;

/// Marks "no node" (the parent of the root, or an unknown token).
pub const NO_NODE: NodeId = NodeId::MAX;

/// Which exclusions apply: one lens per window (see the module's text).
pub type LensId = usize;

/// The lens that leaves nothing out.
pub const ALL: LensId = 0;

/// What an entry is.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
    /// Symbolic link, junction or other reparse point. Never followed.
    Link,
}

/// How far the scan of a folder got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirState {
    /// Found, but its contents have not arrived yet.
    Pending,
    /// Its own entries are known; some subdirectory is still being scanned.
    Listed,
    /// Everything below it is known. Files are always complete.
    Complete,
}

/// An entry as a window sees it – a copy, put together from its rows and
/// the window's lens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    /// The folder it is in; [`NO_NODE`] for the virtual root.
    pub parent: NodeId,
    /// The first of its children, which are stored next to each other.
    pub first_child: NodeId,
    /// How many children it has, removed and hidden ones included; 0 for files.
    pub child_count: u32,
    /// File, folder or link.
    pub kind: NodeKind,
    /// How far its scan got; files are always complete.
    pub state: DirState,
    /// The directory, or something below it, could not be read completely.
    pub has_errors: bool,
    /// Deleted after the scan; views skip it.
    pub removed: bool,
    /// Left out by the window's exclusions (itself or a folder above it);
    /// views skip it and it counts for nothing in the totals.
    pub hidden: bool,
    /// A folder with a `.git` entry: a Git repository (or a worktree or
    /// submodule of one).
    pub repository: bool,
    /// A folder read only when it is opened, and not read yet (see
    /// [`FsTree::list_on_demand`]).
    pub on_demand: bool,
    /// In the network: its subfolders are read only when opened, one level
    /// at a time.
    pub shallow: bool,
    /// Logical size in bytes; for a directory the sum of everything below it
    /// that the exclusions leave visible.
    pub size: u64,
    /// What it takes on the drive ("size on disk"): whole clusters, less
    /// when compressed, nothing for a file kept in the cloud; for a
    /// directory the sum like `size`.
    pub allocated: u64,
    /// Compressed by the file system (NTFS): Explorer shows it in blue.
    pub compressed: bool,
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
    /// A folder – drives and the virtual root count as folders.
    pub fn is_dir(&self) -> bool {
        self.kind == NodeKind::Dir
    }

    /// Everything below it is known; files always are.
    pub fn is_complete(&self) -> bool {
        self.state == DirState::Complete
    }

    /// All its children, removed and hidden ones included; empty for files.
    pub fn children(&self) -> Range<NodeId> {
        self.first_child..self.first_child + self.child_count
    }
}

/// `Row::flags`: deleted after the scan.
const REMOVED: u8 = 1;
/// `Row::flags`: compressed by the file system.
const COMPRESSED: u8 = 2;
/// `Folder::flags`: something below could not be read.
const HAS_ERRORS: u8 = 1;
/// `Folder::flags`: holds a `.git` entry.
const REPOSITORY: u8 = 2;
/// `Folder::flags`: read only when asked, and not asked yet.
const ON_DEMAND: u8 = 4;
/// `Folder::flags`: its subfolders are read only when asked, one level at a
/// time (the network).
const SHALLOW: u8 = 8;
/// `Row::folder` of files and links.
const NO_FOLDER: u32 = u32::MAX;

/// One per entry: 40 bytes.
#[derive(Clone, Copy, Debug)]
struct Row {
    parent: NodeId,
    name_offset: u32,
    /// Its row in `folders`; [`NO_FOLDER`] for files and links.
    folder: u32,
    name_len: u16,
    kind: NodeKind,
    /// [`REMOVED`], [`COMPRESSED`].
    flags: u8,
    /// A file's size (a folder's totals are in the lenses).
    size: u64,
    /// What a file takes on the drive.
    allocated: u64,
    /// Seconds since 1970 (UTC) – until 2106; 0 if unknown or earlier.
    modified: u32,
    created: u32,
}

impl Row {
    fn removed(&self) -> bool {
        self.flags & REMOVED != 0
    }

    /// Takes over sizes and attributes of a scanned entry.
    fn with(mut self, entry: &Entry) -> Self {
        self.size = entry.size;
        self.allocated = entry.allocated;
        if entry.compressed {
            self.flags |= COMPRESSED;
        }
        self
    }
}

/// What only a folder needs: 20 bytes.
#[derive(Clone, Copy, Debug)]
struct Folder {
    first_child: NodeId,
    child_count: u32,
    /// Subdirectories not yet complete.
    pending_subdirs: u32,
    /// Newest modification of anything below it, like `Row::modified`.
    newest: u32,
    state: DirState,
    /// [`HAS_ERRORS`], [`REPOSITORY`], [`ON_DEMAND`], [`SHALLOW`].
    flags: u8,
    /// Rows kept free right after its entries, for entries to come: a
    /// folder listed again with something new gets some (see
    /// [`FsTree::relist`]), so what comes next fits in without moving
    /// anything. (Fits where the struct had padding.)
    spare: u16,
}

impl Folder {
    fn new(modified: u32) -> Self {
        Self { first_child: 0, child_count: 0, pending_subdirs: 0, newest: modified, state: DirState::Pending, flags: 0, spare: 0 }
    }

    fn children(&self) -> Range<NodeId> {
        self.first_child..self.first_child + self.child_count
    }
}

/// What lies below a folder, as one lens counts it: 24 bytes. Fewer files
/// and folders than there can be entries, so 32 bits are enough.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Totals {
    size: u64,
    allocated: u64,
    files: u32,
    dirs: u32,
}

/// What an entry adds to the folders above it.
#[derive(Clone, Copy, Debug, Default)]
struct Weight {
    bytes: u64,
    allocated: u64,
    files: u64,
    dirs: u64,
}

impl Weight {
    fn add(&mut self, other: Weight) {
        self.bytes += other.bytes;
        self.allocated += other.allocated;
        self.files += other.files;
        self.dirs += other.dirs;
    }
}

/// What a window's exclusions leave out and its totals without it, worked
/// out on a thread (see [`FsTree::count_without`]).
#[derive(Debug)]
pub struct Counted {
    lens: Lens,
    /// The tree's version it was worked out for.
    version: u64,
}

/// What a window leaves out, and its totals without it.
#[derive(Debug, Default)]
struct Lens {
    /// `None`: leaves nothing out – then [`ALL`] counts for it.
    filter: Option<ExclusionMatcher>,
    /// One bit per entry: left out (itself or a folder above it).
    hidden: Vec<u64>,
    /// Per folder row.
    totals: Vec<Totals>,
    /// Counts changes of its exclusions; part of its views' versions.
    changes: u64,
}

impl Lens {
    fn hides(&self, id: NodeId) -> bool {
        let id = id as usize;
        self.hidden.get(id / 64).is_some_and(|word| word >> (id % 64) & 1 != 0)
    }

    fn hide(&mut self, id: NodeId) {
        let id = id as usize;
        if self.hidden.len() <= id / 64 {
            let more = id / 64 + 1 - self.hidden.len();
            grow(&mut self.hidden, more);
            self.hidden.resize(id / 64 + 1, 0);
        }
        self.hidden[id / 64] |= 1 << (id % 64);
    }

    /// What `id` adds to its parent's totals.
    fn weight(&self, rows: &[Row], id: NodeId) -> Weight {
        let row = &rows[id as usize];
        match row.kind {
            NodeKind::Dir => {
                let t = self.totals[row.folder as usize];
                Weight { bytes: t.size, allocated: t.allocated, files: u64::from(t.files), dirs: u64::from(t.dirs) + 1 }
            }
            NodeKind::File => Weight { bytes: row.size, allocated: row.allocated, files: 1, dirs: 0 },
            NodeKind::Link => Weight { bytes: row.size, allocated: row.allocated, files: 0, dirs: 0 },
        }
    }

    /// Adds `weight` to `from` and every folder above it – or, with `take`,
    /// takes it off.
    fn change(&mut self, rows: &[Row], from: NodeId, Weight { bytes, allocated, files, dirs }: Weight, take: bool) {
        let mut ancestor = from;
        while ancestor != NO_NODE {
            let row = &rows[ancestor as usize];
            let t = &mut self.totals[row.folder as usize];
            if take {
                t.size = t.size.saturating_sub(bytes);
                t.allocated = t.allocated.saturating_sub(allocated);
                t.files = t.files.saturating_sub(narrow(files));
                t.dirs = t.dirs.saturating_sub(narrow(dirs));
            } else {
                t.size += bytes;
                t.allocated += allocated;
                t.files = narrow(u64::from(t.files) + files);
                t.dirs = narrow(u64::from(t.dirs) + dirs);
            }
            ancestor = row.parent;
        }
    }
}

/// The lenses kept up to date: [`ALL`] and those with exclusions.
fn kept(lenses: &mut [Lens]) -> impl Iterator<Item = &mut Lens> {
    lenses.iter_mut().enumerate().filter(|(ix, lens)| *ix == ALL || lens.filter.is_some()).map(|(_, lens)| lens)
}

/// A time as stored: seconds since 1970 in 32 bits (until 2106); earlier
/// ones count as unknown.
fn stamp(seconds: i64) -> u32 {
    seconds.clamp(0, i64::from(u32::MAX)) as u32
}

/// A count as stored (see [`Totals`]).
fn narrow(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Room for `more` in `table`: a quarter more at a time, not twice as much.
fn grow<T>(table: &mut Vec<T>, more: usize) {
    if table.capacity() - table.len() < more {
        table.reserve_exact((table.len() / 4).max(more).max(1024));
    }
}

fn name_of<'a>(names: &'a str, row: &Row) -> &'a str {
    let start = row.name_offset as usize;
    &names[start..start + usize::from(row.name_len)]
}

/// The index of everything scanned; see the module's text.
#[derive(Debug)]
pub struct FsTree {
    rows: Vec<Row>,
    folders: Vec<Folder>,
    names: String,
    /// Display names of the top-level entries (drive labels).
    labels: Vec<String>,
    /// Shares of the network read somewhere else – on Linux where GVfs
    /// mounted them –, by computer and share in lower case (see
    /// [`FsTree::set_share_mount`]).
    share_mounts: HashMap<(String, String), PathBuf>,
    /// Node of each directory token; `NO_NODE` until its parent's listing arrived.
    tokens: Vec<NodeId>,
    /// Hands out tokens; shared with every scanner feeding this tree.
    next_token: Arc<AtomicU32>,
    /// Folders scans of this tree skip.
    excluded: Arc<Vec<PathBuf>>,
    /// By [`LensId`]; [`ALL`] is always there.
    lenses: Vec<Lens>,
    /// Entries that could not be read so far.
    pub errors: u64,
    version: u64,
    /// Like `version`, but only for changes of which entries exist (not of
    /// sizes): lists need to be rebuilt only then.
    structure: u64,
    /// Entries that moved to new rows when their folder was listed again
    /// with something new in it (see [`FsTree::moved`]).
    moved: HashMap<NodeId, NodeId>,
    /// Folders listed again whose listing is still to come, with its token:
    /// should one move to a new row before (its folder listed again with
    /// something new), its listing goes along (see `move_row`).
    relisting: Vec<(DirToken, NodeId)>,
    /// What changed in which entries there are, with the `structure` it
    /// made (see [`FsTree::changes_since`]); the oldest are forgotten.
    changes: VecDeque<(u64, Change)>,
    /// `changes` holds all there were after this `structure`.
    changes_from: u64,
}

/// How many moves [`FsTree::moved`] remembers at most; older ones are
/// forgotten (lists ask right after a move).
const MOVES_KEPT: usize = 1 << 18;

/// Rows kept free behind a folder's entries when it is listed again with
/// something new and needs a new block: a quarter of its entries, at least
/// and at most this many.
const SPARE_MIN: usize = 16;
const SPARE_MAX: usize = 4096;

/// How many changes [`FsTree::changes_since`] remembers at most.
const CHANGES_KEPT: usize = 8192;

/// What changed in which entries there are: what a search keeps up to
/// date with (see [`FsTree::changes_since`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Entries of this folder came, went, or moved to new rows.
    Entries(NodeId),
    /// This entry got a new name.
    Renamed(NodeId),
}

/// How far someone has seen the changes of a tree, as a window sees it
/// (see [`TreeView::changes_since`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChangeMark {
    structure: u64,
    lens: u64,
}

/// How many listings to come [`FsTree::relist_token`] keeps track of; the
/// oldest are forgotten (a listing comes right after it was asked for).
const RELISTS_KEPT: usize = 4096;

impl FsTree {
    /// A tree with the virtual root and one pending directory per scan root.
    /// Root `i` gets directory token `i`.
    pub fn new<'a>(roots: impl IntoIterator<Item = (&'a Path, &'a str)>) -> Self {
        Self::with_on_demand(roots, [])
    }

    /// Like [`FsTree::new`], and after the roots more top-level folders
    /// that are read only when opened (see [`FsTree::list_on_demand`]):
    /// network drives, the network. Those with `true` are shallow: their
    /// folders are read one level at a time, each when it is opened.
    pub fn with_on_demand<'a>(
        roots: impl IntoIterator<Item = (&'a Path, &'a str)>,
        on_demand: impl IntoIterator<Item = (&'a Path, &'a str, bool)>,
    ) -> Self {
        let mut tree = Self {
            rows: Vec::new(),
            folders: Vec::new(),
            names: String::new(),
            labels: Vec::new(),
            share_mounts: HashMap::new(),
            tokens: Vec::new(),
            next_token: Arc::new(AtomicU32::new(0)),
            excluded: Arc::new(Vec::new()),
            lenses: vec![Lens::default()],
            errors: 0,
            version: 0,
            structure: 0,
            moved: HashMap::new(),
            relisting: Vec::new(),
            changes: VecDeque::new(),
            changes_from: 0,
        };
        tree.push(NO_NODE, "", NodeKind::Dir, 0, 0);
        let first = tree.rows.len() as NodeId;
        for (path, label) in roots {
            let id = tree.push(0, &path.to_string_lossy(), NodeKind::Dir, 0, 0);
            tree.tokens.push(id);
            tree.labels.push(label.to_string());
        }
        let scanned = tree.rows.len() as u32 - first;
        tree.next_token.store(scanned, Ordering::Relaxed);
        for (path, label, shallow) in on_demand {
            let id = tree.push(0, &path.to_string_lossy(), NodeKind::Dir, 0, 0);
            tree.folder_mut(id).flags |= if shallow { ON_DEMAND | SHALLOW } else { ON_DEMAND };
            tree.labels.push(label.to_string());
        }
        let count = tree.rows.len() as u32 - first;
        let root = &mut tree.folders[0];
        root.first_child = first;
        root.child_count = count;
        root.pending_subdirs = scanned;
        root.state = if scanned == 0 { DirState::Complete } else { DirState::Listed };
        tree
    }

    /// The token under which the folder `id` is to be listed now – one that
    /// is read only when opened, and not yet (see [`Node::on_demand`]). From
    /// now on the folders above it wait for it. `None` for anything else.
    pub fn list_on_demand(&mut self, id: NodeId) -> Option<DirToken> {
        let folder = self.folder(id)?;
        if folder.state != DirState::Pending
            || folder.flags & ON_DEMAND == 0
            || self.ancestors_and_self(id).any(|a| self.row(a).removed())
        {
            return None;
        }
        self.folder_mut(id).flags &= !ON_DEMAND;
        self.wait_for(id);
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        self.point_token(token, id);
        self.version += 1;
        self.structure += 1;
        Some(token)
    }

    /// Adds the folders `names` to the folder `parent` – each read only when
    /// opened (see [`FsTree::list_on_demand`]), shallow if `parent` is –;
    /// names already there stay as they are (case does not count, on every
    /// platform, as in SMB). A `parent` not read yet counts as read now.
    /// Something new needs a new block of rows: the entries
    /// already there move along (see [`FsTree::moved`]). Returns the node of
    /// each name. For the computers of the network and their shares; not for
    /// the virtual root.
    pub fn add_on_demand(&mut self, parent: NodeId, names: &[String]) -> Vec<NodeId> {
        let Some(folder) = self.folder(parent).copied() else { return Vec::new() };
        if parent == 0 || self.ancestors_and_self(parent).any(|a| self.row(a).removed()) {
            return Vec::new();
        }
        let mut changed = folder.state == DirState::Pending;
        if folder.state == DirState::Pending {
            if folder.flags & ON_DEMAND != 0 {
                // Nobody waits for it.
                let f = self.folder_mut(parent);
                f.flags &= !ON_DEMAND;
                f.state = DirState::Complete;
            } else {
                // Its listing was asked for: the folders above wait for it.
                self.folder_mut(parent).state = DirState::Listed;
                self.complete(parent);
            }
        }
        let mut seen: std::collections::HashSet<String> = self.live_children(parent).map(|c| self.name(c).to_lowercase()).collect();
        let fresh: Vec<&String> = names.iter().filter(|n| !n.is_empty() && seen.insert(n.to_lowercase())).collect();
        if !fresh.is_empty() {
            changed = true;
            if self.moved.len() > MOVES_KEPT {
                self.moved.clear();
            }
            let old: Vec<NodeId> = self.live_children(parent).collect();
            let first = self.rows.len() as NodeId;
            grow(&mut self.rows, old.len() + fresh.len());
            for child in old {
                self.move_row(child);
            }
            let shallow = folder.flags & SHALLOW;
            let added: Vec<NodeId> = fresh
                .into_iter()
                .map(|name| {
                    let id = self.push(parent, name, NodeKind::Dir, 0, 0);
                    self.folder_mut(id).flags |= ON_DEMAND | shallow;
                    id
                })
                .collect();
            let count = self.rows.len() as u32 - first;
            let f = self.folder_mut(parent);
            f.first_child = first;
            f.child_count = count;
            f.spare = 0;
            // Each lens: what it leaves out; the rest counts as folders above.
            let paths = self.paths_wanted(added.iter().copied());
            let Self { rows, names, lenses, .. } = self;
            for lens in kept(lenses) {
                let parent_hidden = lens.hides(parent);
                let mut dirs = 0;
                for &child in &added {
                    let path = || paths.get(&child).cloned().unwrap_or_default();
                    if parent_hidden || lens.filter.as_ref().is_some_and(|f| f.excludes_at(name_of(names, &rows[child as usize]), true, 0, path)) {
                        lens.hide(child);
                    } else {
                        dirs += 1;
                    }
                }
                if dirs > 0 {
                    lens.change(rows, parent, Weight { dirs, ..Weight::default() }, false);
                }
            }
        }
        if changed {
            self.version += 1;
            self.structure += 1;
            self.note(Change::Entries(parent));
        }
        let children: HashMap<String, NodeId> = self.live_children(parent).map(|c| (self.name(c).to_lowercase(), c)).collect();
        names.iter().filter_map(|n| children.get(&n.to_lowercase()).copied()).collect()
    }

    /// The network's folder (see [`crate::network`]), if the tree has one.
    pub fn network(&self) -> Option<NodeId> {
        self.folders[0].children().find(|&top| self.name(top) == NETWORK)
    }

    /// How deep `id` lies in the network: 0 for the network itself, 1 for
    /// a computer, 2 for a share, more for the folders on it. `None` outside.
    pub fn network_depth(&self, id: NodeId) -> Option<usize> {
        let network = self.network()?;
        self.ancestors_and_self(id).position(|a| a == network)
    }

    /// The share `share` of `server` is read at `mount` (on Linux where GVfs
    /// mounted it): from now on the paths of what lies on it start there,
    /// and paths there lead to it. Names count without case.
    pub fn set_share_mount(&mut self, server: &str, share: &str, mount: PathBuf) {
        self.share_mounts.insert((server.to_lowercase(), share.to_lowercase()), mount);
        self.version += 1;
    }

    /// Where the share `share` of `server` is read, if not at its UNC path
    /// (see [`FsTree::set_share_mount`]).
    pub fn share_mount(&self, server: &str, share: &str) -> Option<&Path> {
        if self.share_mounts.is_empty() {
            return None;
        }
        self.share_mounts.get(&(server.to_lowercase(), share.to_lowercase())).map(PathBuf::as_path)
    }

    /// Copies the entry `old` to a new row at the end of the table; its old
    /// row counts as removed, [`FsTree::moved`] tells where it went. What lies
    /// below it, and a listing still to come for it, follow it.
    fn move_row(&mut self, old: NodeId) -> NodeId {
        let new = self.rows.len() as NodeId;
        let row = self.rows[old as usize];
        self.rows.push(row);
        self.rows[old as usize].flags |= REMOVED;
        self.moved.insert(old, new);
        if let Some(folder) = self.folder(new).copied() {
            for below in folder.children() {
                self.rows[below as usize].parent = new;
            }
            // Its listing is still to come: under the new row. (Folders read
            // only on demand have no listing coming.)
            if folder.state == DirState::Pending
                && folder.flags & ON_DEMAND == 0
                && let Some(token) = self.tokens.iter().rposition(|&t| t == old)
            {
                self.tokens[token] = new;
            }
            // Listed again, the listing still to come: under the new row.
            for (token, node) in &mut self.relisting {
                if *node == old {
                    *node = new;
                    self.tokens[*token as usize] = new;
                }
            }
        }
        for lens in kept(&mut self.lenses) {
            if lens.hides(old) {
                lens.hide(new);
            }
        }
        new
    }

    /// Every folder above `id` waits for it (again): counts it as not
    /// complete, and those that were complete are not any more.
    fn wait_for(&mut self, id: NodeId) {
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
    }

    fn push(&mut self, parent: NodeId, name: &str, kind: NodeKind, modified: i64, created: i64) -> NodeId {
        let row = self.new_row(parent, name, kind, modified, created);
        self.push_row(row)
    }

    /// A scanned entry at the end of the table.
    fn push_entry(&mut self, parent: NodeId, entry: &Entry) -> NodeId {
        let row = self.new_row(parent, &entry.name, entry.kind, entry.modified, entry.created).with(entry);
        self.push_row(row)
    }

    fn push_row(&mut self, row: Row) -> NodeId {
        let id = NodeId::try_from(self.rows.len()).expect("more than 4 billion entries");
        grow(&mut self.rows, 1);
        self.rows.push(row);
        id
    }

    /// Like [`FsTree::push`], into the row `at` kept free for it (see
    /// `Folder::spare`).
    fn put(&mut self, at: NodeId, parent: NodeId, entry: &Entry) -> NodeId {
        self.rows[at as usize] = self.new_row(parent, &entry.name, entry.kind, entry.modified, entry.created).with(entry);
        at
    }

    /// A row kept free behind a folder's entries: counts as removed until
    /// it is used.
    fn free_row(parent: NodeId) -> Row {
        Row { parent, name_offset: 0, folder: NO_FOLDER, name_len: 0, kind: NodeKind::File, flags: REMOVED, size: 0, allocated: 0, modified: 0, created: 0 }
    }

    /// A row for a new entry: its name in the pool, a folder its folder row.
    fn new_row(&mut self, parent: NodeId, name: &str, kind: NodeKind, modified: i64, created: i64) -> Row {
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
            for lens in kept(&mut self.lenses) {
                grow(&mut lens.totals, 1);
                lens.totals.push(Totals::default());
            }
            (self.folders.len() - 1) as u32
        } else {
            NO_FOLDER
        };
        Row { parent, name_offset, folder, name_len: len as u16, kind, flags: 0, size: 0, allocated: 0, modified, created: stamp(created) }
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

    /// The lens a window with `lens` reads: its own if it leaves something
    /// out, else [`ALL`].
    fn lens(&self, lens: LensId) -> &Lens {
        match self.lenses.get(lens) {
            Some(own) if own.filter.is_some() => own,
            _ => &self.lenses[ALL],
        }
    }

    /// Add one directory's entries. Listings for unknown or already listed
    /// directories are ignored (unless listed again, see
    /// [`FsTree::relist_token`]).
    pub fn apply(&mut self, listing: Listing) {
        if listing.relist {
            self.relist(listing);
            return;
        }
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
        let (mut subdirs, mut repository, mut newest) = (0u32, false, 0u32);
        let shallow = self.folder(id).map_or(0, |f| f.flags & SHALLOW);
        for entry in listing.entries {
            repository |= entry.name == ".git";
            let child = self.push_entry(id, &entry);
            newest = newest.max(stamp(entry.modified));
            match entry.subdir {
                Some(token) => {
                    self.point_token(token, child);
                    subdirs += 1;
                }
                // A folder no listing comes for (a shallow listing): read
                // when it is opened.
                None if entry.kind == NodeKind::Dir => self.folder_mut(child).flags |= ON_DEMAND | shallow,
                None => {}
            }
        }

        let folder = self.folder_mut(id);
        folder.first_child = first;
        folder.child_count = count;
        folder.spare = 0;
        folder.state = DirState::Listed;
        folder.pending_subdirs = subdirs;
        if repository {
            folder.flags |= REPOSITORY;
        }

        self.raise_newest(id, newest);
        self.note_errors(id, listing.errors);
        self.count_new(id, first..first + count);

        if subdirs == 0 {
            self.complete(id);
        }
        self.version += 1;
        self.structure += 1;
        self.note(Change::Entries(id));
    }

    /// The exclusions of the window with `lens`: what they leave out is
    /// hidden in its views, and its totals are without it. `None` (or empty
    /// exclusions) shows everything. Entries arriving later are filtered as
    /// they come. [`ALL`] cannot leave anything out.
    pub fn set_exclusions(&mut self, lens: LensId, exclusions: Option<&Exclusions>) {
        if lens == ALL {
            return;
        }
        let filter = exclusions.map(Exclusions::matcher).filter(|m| !m.is_empty());
        if self.lenses.len() <= lens {
            self.lenses.resize_with(lens + 1, Lens::default);
        }
        if self.lenses[lens].filter == filter {
            return;
        }
        let counted = self.count_with(filter);
        self.take_counted(lens, counted);
    }

    /// What `exclusions` leave out and the totals without it, for a
    /// window's lens: it goes through the whole tree, but only reads it –
    /// so a thread can, and the window gives it to its lens then (see
    /// [`FsTree::take_counted`]).
    pub fn count_without(&self, exclusions: Option<&Exclusions>) -> Counted {
        self.count_with(exclusions.map(Exclusions::matcher).filter(|m| !m.is_empty()))
    }

    /// Gives the window with `lens` what [`FsTree::count_without`] worked
    /// out – if the tree is as it was then. If it changed meanwhile,
    /// nothing changes and it is `false`: to be worked out again.
    pub fn take_counted(&mut self, lens: LensId, counted: Counted) -> bool {
        if counted.version != self.version {
            return false;
        }
        if lens == ALL {
            return true;
        }
        if self.lenses.len() <= lens {
            self.lenses.resize_with(lens + 1, Lens::default);
        }
        let own = &mut self.lenses[lens];
        *own = Lens { changes: own.changes + 1, ..counted.lens };
        true
    }

    /// The window with `lens` is gone: its lens with it.
    pub fn drop_lens(&mut self, lens: LensId) {
        if lens != ALL && lens < self.lenses.len() {
            self.lenses[lens] = Lens { changes: self.lenses[lens].changes + 1, ..Lens::default() };
        }
    }

    /// A window's lens with `filter` (none: [`ALL`] counts for it).
    fn count_with(&self, filter: Option<ExclusionMatcher>) -> Counted {
        let lens = if filter.is_some() { self.count_lens(filter) } else { Lens::default() };
        Counted { lens, version: self.version }
    }

    /// Counts `lens` afresh, as `count_lens` does.
    #[cfg(test)]
    fn recount(&mut self, lens: LensId) {
        let filter = self.lenses[lens].filter.take();
        let changes = self.lenses[lens].changes;
        self.lenses[lens] = Lens { changes, ..self.count_lens(filter) };
    }

    /// What `filter` hides and all folder totals without it, from the
    /// leaves: down from the root (hiding), then back up (summing). Not in
    /// the order of the rows: a folder listed again moves its entries
    /// behind what lies below them (see [`FsTree::relist`]).
    fn count_lens(&self, filter: Option<ExclusionMatcher>) -> Lens {
        let Self { rows, folders, names, .. } = self;
        let mut lens = Lens { hidden: vec![0; rows.len().div_ceil(64)], ..Lens::default() };
        lens.totals = vec![Totals::default(); folders.len()];
        // Every live folder, level by level: each before those below it.
        let mut order: Vec<NodeId> = vec![0];
        let mut next = 0;
        while let Some(&id) = order.get(next) {
            next += 1;
            for child in folders[rows[id as usize].folder as usize].children() {
                let row = &rows[child as usize];
                if row.removed() {
                    continue;
                }
                // Drives are never left out.
                if id != 0
                    && (lens.hides(id)
                        || filter
                            .as_ref()
                            .is_some_and(|f| f.excludes_node_at(child, name_of(names, row), row.kind == NodeKind::Dir, row.size, || self.path(child))))
                {
                    lens.hide(child);
                }
                if row.kind == NodeKind::Dir {
                    order.push(child);
                }
            }
        }
        for &id in order.iter().rev() {
            let folder = rows[id as usize].folder as usize;
            let mut t = Totals::default();
            for child in folders[folder].children() {
                if rows[child as usize].removed() || lens.hides(child) {
                    continue;
                }
                let Weight { bytes, allocated, files, dirs } = lens.weight(rows, child);
                // Drives are not counted as folders of the virtual root.
                let dirs = if id == 0 { dirs.saturating_sub(1) } else { dirs };
                t.size += bytes;
                t.allocated += allocated;
                t.files = narrow(u64::from(t.files) + files);
                t.dirs = narrow(u64::from(t.dirs) + dirs);
            }
            lens.totals[folder] = t;
        }
        lens.filter = filter;
        lens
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
            debug_assert!(p.pending_subdirs > 0, "a folder nobody waited for");
            p.pending_subdirs = p.pending_subdirs.saturating_sub(1);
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
        for lens in &mut self.lenses {
            lens.hidden.shrink_to_fit();
            lens.totals.shrink_to_fit();
        }
    }

    /// After a delete on disk: hide `id` and take its size out of every ancestor.
    pub fn remove(&mut self, id: NodeId) {
        if id == 0 || self.row(id).removed() {
            return;
        }
        self.rows[id as usize].flags |= REMOVED;
        let Self { rows, lenses, .. } = self;
        let parent = rows[id as usize].parent;
        for lens in kept(lenses) {
            // A hidden entry was never counted.
            if !lens.hides(id) {
                let weight = lens.weight(rows, id);
                lens.change(rows, parent, weight, true);
            }
        }
        // A directory still being scanned will never finish now; let its
        // parent stop waiting for it. One read only when opened, and not
        // opened yet, was never waited for.
        if self.folder(id).is_some_and(|f| f.state != DirState::Complete && f.flags & ON_DEMAND == 0) {
            self.complete(id);
        }
        self.version += 1;
        self.structure += 1;
        self.note(Change::Entries(self.rows[id as usize].parent));
    }

    /// A file changed outside the app: its new sizes and time. The totals
    /// above it follow.
    pub fn update_file(&mut self, id: NodeId, size: u64, allocated: u64, compressed: bool, modified: i64) {
        let modified = stamp(modified);
        let row = &mut self.rows[id as usize];
        let flags = if compressed { row.flags | COMPRESSED } else { row.flags & !COMPRESSED };
        if row.kind != NodeKind::File || row.removed() || (row.size == size && row.allocated == allocated && row.flags == flags && row.modified == modified) {
            return;
        }
        row.flags = flags;
        let old = Weight { bytes: row.size, allocated: row.allocated, ..Weight::default() };
        row.size = size;
        row.allocated = allocated;
        row.modified = modified;
        let parent = row.parent;
        let Self { rows, lenses, .. } = self;
        for lens in kept(lenses) {
            // A hidden entry was never counted.
            if !lens.hides(id) {
                lens.change(rows, parent, old, true);
                lens.change(rows, parent, Weight { bytes: size, allocated, ..Weight::default() }, false);
            }
        }
        self.raise_newest(parent, modified);
        self.version += 1;
    }

    /// A folder's own last change as found on disk (its own listing does
    /// not bring it, only that of the folder it is in).
    pub fn set_folder_time(&mut self, id: NodeId, modified: i64) {
        let modified = stamp(modified);
        let row = &mut self.rows[id as usize];
        if row.kind != NodeKind::Dir || row.removed() || row.modified == modified {
            return;
        }
        row.modified = modified;
        self.raise_newest(id, modified);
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
        for child in folder.children() {
            self.rows[child as usize].flags |= REMOVED;
        }
        // What lies below it goes – from it and from every folder above.
        let Self { rows, lenses, .. } = self;
        for lens in kept(lenses) {
            let t = lens.totals[rows[id as usize].folder as usize];
            let below = Weight { bytes: t.size, allocated: t.allocated, files: u64::from(t.files), dirs: u64::from(t.dirs) };
            lens.change(rows, id, below, true);
        }
        let f = self.folder_mut(id);
        f.first_child = 0;
        f.child_count = 0;
        f.spare = 0;
        // In the network it stays shallow.
        f.flags &= SHALLOW;
        f.state = DirState::Pending;

        // Every ancestor that was complete waits for this directory again.
        self.wait_for(id);

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        self.point_token(token, id);
        self.version += 1;
        self.structure += 1;
        self.note(Change::Entries(id));
        Some(token)
    }

    /// The listing under `token` is for `id`.
    fn point_token(&mut self, token: DirToken, id: NodeId) {
        let ix = token as usize;
        if self.tokens.len() <= ix {
            self.tokens.resize(ix + 1, NO_NODE);
        }
        self.tokens[ix] = id;
    }

    /// `stamp` is new at `from` or below it: it spreads up while it is newer
    /// than what the ancestors already know (an ancestor is never older than
    /// its child).
    fn raise_newest(&mut self, from: NodeId, stamp: u32) {
        let mut ancestor = from;
        while ancestor != NO_NODE && self.newest_of(ancestor) < stamp {
            self.folder_mut(ancestor).newest = stamp;
            ancestor = self.row(ancestor).parent;
        }
    }

    /// Listing `id` met `errors` entries it could not read: counted, and
    /// `id` and every folder above it marked.
    fn note_errors(&mut self, id: NodeId, errors: u32) {
        self.errors += u64::from(errors);
        if errors > 0 {
            for ancestor in self.ancestors_and_self(id).collect::<Vec<_>>() {
                self.folder_mut(ancestor).flags |= HAS_ERRORS;
            }
        }
    }

    /// `children` are new below `parent`: in every lens, those it leaves out
    /// (all of them where it hides `parent`) are hidden, the rest count up
    /// from `parent` – a hidden folder counts for nothing above it.
    fn count_new(&mut self, parent: NodeId, children: impl Iterator<Item = NodeId> + Clone) {
        let paths = self.paths_wanted(children.clone());
        let Self { rows, names, lenses, .. } = self;
        for lens in kept(lenses) {
            let parent_hidden = lens.hides(parent);
            let mut sum = Weight::default();
            for child in children.clone() {
                let row = &rows[child as usize];
                let path = || paths.get(&child).cloned().unwrap_or_default();
                if parent_hidden || lens.filter.as_ref().is_some_and(|f| f.excludes_at(name_of(names, row), row.kind == NodeKind::Dir, row.size, path)) {
                    lens.hide(child);
                    continue;
                }
                sum.add(lens.weight(rows, child));
            }
            if !parent_hidden {
                lens.change(rows, parent, sum, false);
            }
        }
    }

    /// The paths of those of `ids` a lens may leave out by their whole
    /// path (see [`ExclusionMatcher::wants_path`]) – mostly none, as no
    /// lens has a path given.
    fn paths_wanted(&self, ids: impl Iterator<Item = NodeId>) -> HashMap<NodeId, PathBuf> {
        let filters: Vec<&ExclusionMatcher> = self.lenses.iter().filter_map(|lens| lens.filter.as_ref()).filter(|f| f.has_paths()).collect();
        if filters.is_empty() {
            return HashMap::new();
        }
        ids.filter(|&id| {
            let is_dir = self.row(id).kind == NodeKind::Dir;
            filters.iter().any(|f| f.wants_path(self.name(id), is_dir))
        })
        .map(|id| (id, self.path(id)))
        .collect()
    }

    /// A token under which the directory `id` may be listed again – its own
    /// entries only, see [`FsTree::apply`]. `None` for files, removed
    /// directories and ones whose listing is still to come (it brings what
    /// is there now anyway).
    pub fn relist_token(&mut self, id: NodeId) -> Option<DirToken> {
        let folder = self.folder(id)?;
        if folder.state == DirState::Pending || id == 0 || self.ancestors_and_self(id).any(|a| self.row(a).removed()) {
            return None;
        }
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        self.point_token(token, id);
        if self.relisting.len() >= RELISTS_KEPT {
            self.relisting.drain(..RELISTS_KEPT / 2);
        }
        self.relisting.push((token, id));
        Some(token)
    }

    /// The listing of a directory listed again (see
    /// [`FsTree::relist_token`]): what is gone goes, what is new comes (new
    /// folders with their own listings, as in a scan), sizes, times and
    /// spelling follow. Known subfolders keep everything known below them.
    /// Something new goes into the rows kept free behind the folder's
    /// entries (`Folder::spare`); if there are not enough, it needs a new
    /// block of rows for all of them, with room kept free again: the others
    /// move along – their old rows count as removed, and [`FsTree::moved`]
    /// tells where they went.
    fn relist(&mut self, listing: Listing) {
        self.relisting.retain(|&(token, _)| token != listing.token);
        let Some(&id) = self.tokens.get(listing.token as usize) else { return };
        if id == NO_NODE || self.folder(id).is_none_or(|f| f.state == DirState::Pending) {
            return;
        }
        self.tokens[listing.token as usize] = NO_NODE;
        if self.ancestors_and_self(id).any(|a| self.row(a).removed()) {
            return;
        }

        // Each entry: the child it continues (same name, same kind), if any.
        let mut known: HashMap<String, NodeId> = self.live_children(id).map(|c| (name_key(self.name(c)), c)).collect();
        let continues: Vec<Option<NodeId>> = listing
            .entries
            .iter()
            .map(|entry| {
                let key = name_key(&entry.name);
                let child = *known.get(&key)?;
                (self.row(child).kind == entry.kind).then(|| known.remove(&key)).flatten()
            })
            .collect();
        // What is gone goes.
        for child in known.into_values() {
            self.remove(child);
        }

        let mut newest = 0u32;
        let mut continued = Vec::new();
        if continues.iter().all(Option::is_some) {
            // Nothing new: the rows stay.
            continued.extend(listing.entries.iter().zip(&continues).map(|(entry, child)| (entry, child.unwrap_or(NO_NODE))));
        } else {
            let before = *self.folder(id).expect("listed again: a folder");
            let new_count = continues.iter().filter(|c| c.is_none()).count();
            let shallow = before.flags & SHALLOW;
            let (mut subdirs, mut fresh) = (0u32, Vec::new());
            // Room kept free behind its entries: the new ones go there, the
            // rest stays where it is.
            let in_place = new_count <= usize::from(before.spare);
            let (first, count, spare) = if in_place {
                (before.first_child, before.child_count + new_count as u32, before.spare - new_count as u16)
            } else {
                // A new block for all, with room for what comes next: a
                // folder that changed once is likely to change again.
                if self.moved.len() > MOVES_KEPT {
                    self.moved.clear();
                    // Who kept entries from before cannot follow them now.
                    self.forget_changes();
                }
                let spare = (listing.entries.len() / 4).clamp(SPARE_MIN, SPARE_MAX);
                grow(&mut self.rows, listing.entries.len() + spare);
                (self.rows.len() as NodeId, listing.entries.len() as u32, spare as u16)
            };
            let mut free = before.first_child + before.child_count;
            for (entry, child) in listing.entries.iter().zip(&continues) {
                match *child {
                    Some(old) if in_place => continued.push((entry, old)),
                    Some(old) => {
                        let new = self.move_row(old);
                        continued.push((entry, new));
                    }
                    None => {
                        let new = if in_place {
                            free += 1;
                            self.put(free - 1, id, entry)
                        } else {
                            self.push_entry(id, entry)
                        };
                        newest = newest.max(stamp(entry.modified));
                        match entry.subdir {
                            Some(token) => {
                                self.point_token(token, new);
                                subdirs += 1;
                            }
                            // In the network: read when it is opened.
                            None if entry.kind == NodeKind::Dir && shallow != 0 => {
                                self.folder_mut(new).flags |= ON_DEMAND | shallow;
                            }
                            // Known when it was read, gone from here since: what
                            // lies below is not known (F5 reads it).
                            None if entry.kind == NodeKind::Dir => {
                                let folder = self.folder_mut(new);
                                folder.state = DirState::Complete;
                                folder.flags |= HAS_ERRORS;
                            }
                            None => {}
                        }
                        fresh.push(new);
                    }
                }
            }
            if !in_place {
                self.rows.extend((0..spare).map(|_| Self::free_row(id)));
            }
            self.count_new(id, fresh.iter().copied());
            let folder = self.folder_mut(id);
            folder.first_child = first;
            folder.child_count = count;
            folder.spare = spare;
            folder.pending_subdirs += subdirs;
            // New folders to wait for: so does every folder above that was
            // complete.
            if subdirs > 0 && folder.state == DirState::Complete {
                folder.state = DirState::Listed;
                self.wait_for(id);
            }
        }

        // Sizes, times and spelling of what continues.
        for (entry, child) in continued {
            if self.name(child) != entry.name {
                self.rename(child, &entry.name);
            }
            match entry.kind {
                NodeKind::File => self.update_file(child, entry.size, entry.allocated, entry.compressed, entry.modified),
                _ => {
                    let row = &mut self.rows[child as usize];
                    row.modified = stamp(entry.modified);
                    row.created = stamp(entry.created);
                }
            }
        }

        let repository = listing.entries.iter().any(|e| e.name == ".git");
        let folder = self.folder_mut(id);
        if repository {
            folder.flags |= REPOSITORY;
        } else {
            folder.flags &= !REPOSITORY;
        }
        self.raise_newest(id, newest);
        self.note_errors(id, listing.errors);
        self.version += 1;
        self.structure += 1;
        self.note(Change::Entries(id));
    }

    /// Keeps `change` for [`FsTree::changes_since`] – right after the
    /// `structure` it made.
    fn note(&mut self, change: Change) {
        self.changes.push_back((self.structure, change));
        if self.changes.len() > CHANGES_KEPT
            && let Some((at, _)) = self.changes.pop_front()
        {
            self.changes_from = at;
        }
    }

    /// From now on nobody can say what changed before.
    fn forget_changes(&mut self) {
        self.changes.clear();
        self.changes_from = self.structure;
    }

    /// What changed in which entries there are since `structure` (a
    /// [`FsTree::structure_version`] seen before), oldest first. `None` if
    /// that is too long ago to tell – then look at it all anew.
    pub fn changes_since(&self, structure: u64) -> Option<Vec<Change>> {
        if structure < self.changes_from {
            return None;
        }
        // Kept in the order they came: the newer ones are at the back.
        let newer = self.changes.partition_point(|&(at, _)| at <= structure);
        Some(self.changes.range(newer..).map(|&(_, change)| change).collect())
    }

    /// Where `id` went when its folder was listed again with something new
    /// in it (see [`FsTree::relist_token`]); `None` if it did not move.
    pub fn moved(&self, mut id: NodeId) -> Option<NodeId> {
        let mut to = None;
        while let Some(&next) = self.moved.get(&id) {
            to = Some(next);
            id = next;
        }
        to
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
        self.note(Change::Renamed(id));
    }

    /// The tree as the window with `lens` sees it.
    pub fn view(&self, lens: LensId) -> TreeView<'_> {
        TreeView { tree: Borrowed::Plain(self), lens }
    }

    /// `id`, its parent, and so on up to the virtual root.
    pub fn ancestors_and_self(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors((id != NO_NODE).then_some(id), |&a| {
            let parent = self.rows[a as usize].parent;
            (parent != NO_NODE).then_some(parent)
        })
    }

    /// Children that have not been removed or left out by `lens`.
    fn live_children_in(&self, lens: LensId, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let lens = self.lens(lens);
        let children = self.folder(id).map_or(0..0, Folder::children);
        children.filter(move |&c| !self.rows[c as usize].removed() && !lens.hides(c))
    }

    /// Children that have not been removed – everything ([`ALL`]).
    pub fn live_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.live_children_in(ALL, id)
    }

    /// The virtual root above all scanned drives or folders.
    pub fn root(&self) -> NodeId {
        0
    }

    /// Changes with every applied listing; cheap way to see if the tree grew.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Changes when entries appear, go or are renamed – not when only a
    /// size changes (see [`FsTree::update_file`]).
    pub fn structure_version(&self) -> u64 {
        self.structure
    }

    /// Every scan is done: the virtual root is complete.
    pub fn is_complete(&self) -> bool {
        self.folders[0].state == DirState::Complete
    }

    /// Number of entries, the virtual root included.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Nothing scanned yet: only the virtual root is there.
    pub fn is_empty(&self) -> bool {
        self.rows.len() <= 1
    }

    /// The entry `id` as `lens` sees it, put together from its rows.
    fn node_in(&self, lens: LensId, id: NodeId) -> Node {
        let lens = self.lens(lens);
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
            hidden: lens.hides(id),
            repository: false,
            on_demand: false,
            shallow: false,
            size: row.size,
            allocated: row.allocated,
            compressed: row.flags & COMPRESSED != 0,
            files: 0,
            dirs: 0,
            modified,
            created: i64::from(row.created),
            newest: modified,
        };
        if let Some(f) = self.folder(id) {
            let t = lens.totals[row.folder as usize];
            node.first_child = f.first_child;
            node.child_count = f.child_count;
            node.state = f.state;
            node.has_errors = f.flags & HAS_ERRORS != 0;
            node.repository = f.flags & REPOSITORY != 0;
            node.on_demand = f.flags & ON_DEMAND != 0;
            node.shallow = f.flags & SHALLOW != 0;
            node.size = t.size;
            node.allocated = t.allocated;
            node.files = u64::from(t.files);
            node.dirs = u64::from(t.dirs);
            node.newest = i64::from(f.newest);
        }
        node
    }

    /// The entry `id` – counting everything ([`ALL`]).
    pub fn node(&self, id: NodeId) -> Node {
        self.node_in(ALL, id)
    }

    /// What the index holds on the heap: the room its tables have taken.
    pub fn heap_bytes(&self) -> usize {
        self.rows.capacity() * std::mem::size_of::<Row>()
            + self.folders.capacity() * std::mem::size_of::<Folder>()
            + self.names.capacity()
            + self.tokens.capacity() * std::mem::size_of::<NodeId>()
            + self.moved.capacity() * 2 * std::mem::size_of::<NodeId>()
            + self.labels.iter().map(String::capacity).sum::<usize>()
            + self
                .lenses
                .iter()
                .map(|l| l.hidden.capacity() * 8 + l.totals.capacity() * std::mem::size_of::<Totals>())
                .sum::<usize>()
    }

    /// The name as on disk. For a top-level entry this is its full path.
    pub fn name(&self, id: NodeId) -> &str {
        name_of(&self.names, self.row(id))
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

    /// Full path of a node. The virtual root has an empty path. In the
    /// network `\\server\share\…` on every platform – or, for a share read
    /// somewhere else, the path there.
    pub fn path(&self, id: NodeId) -> PathBuf {
        let mut parts = Vec::new();
        let mut current = id;
        while current != NO_NODE && current != 0 {
            parts.push(self.name(current));
            current = self.row(current).parent;
        }
        if parts.len() > 1 && parts.last() == Some(&NETWORK) {
            // Computer, share, folders.
            let below: Vec<&str> = parts[..parts.len() - 1].iter().rev().copied().collect();
            if let [server, share, rest @ ..] = below.as_slice()
                && let Some(mount) = self.share_mount(server, share)
            {
                return rest.iter().fold(mount.to_path_buf(), |path, part| path.join(part));
            }
            return PathBuf::from(format!(r"\\{}", below.join(r"\")));
        }
        parts.iter().rev().collect()
    }

    /// Share of the parent's size as `lens` counts, between 0.0 and 1.0.
    /// The root is 1.0.
    fn share_of_parent_in(&self, lens: LensId, id: NodeId) -> f64 {
        let parent = self.row(id).parent;
        if parent == NO_NODE {
            return 1.0;
        }
        let parent_size = self.node_in(lens, parent).size;
        if parent_size == 0 { 0.0 } else { self.node_in(lens, id).size as f64 / parent_size as f64 }
    }

    /// Share of the parent's size, counting everything ([`ALL`]).
    pub fn share_of_parent(&self, id: NodeId) -> f64 {
        self.share_of_parent_in(ALL, id)
    }

    /// The node for a path, if that part of the tree has been listed (and
    /// `lens` leaves it in). Compares case-insensitively on Windows and macOS.
    fn find_path_in(&self, lens: LensId, path: &Path) -> Option<NodeId> {
        // `\\server\share\…` lies in the network: computer, share, folders
        // (computers and shares named without case, everywhere).
        let network = self.network();
        if let Some(network) = network
            && let Some(unc) = UncPath::parse(&path.to_string_lossy())
        {
            let mut id = network;
            for (depth, part) in unc.parts().iter().enumerate() {
                id = self
                    .live_children_in(lens, id)
                    .find(|&c| if depth < 2 { same_net_name(self.name(c), part) } else { names_equal(self.name(c), part) })?;
            }
            return Some(id);
        }
        // Below a share read somewhere else (see `set_share_mount`).
        if let Some(network) = network
            && let Some((server, share, rest)) = self
                .share_mounts
                .iter()
                .find_map(|((server, share), mount)| strip_prefix(path, mount).map(|rest| (server, share, rest)))
        {
            let mut id = network;
            for part in [server, share] {
                id = self.live_children_in(lens, id).find(|&c| same_net_name(self.name(c), part))?;
            }
            for part in rest {
                id = self.live_children_in(lens, id).find(|&c| names_equal(self.name(c), &part))?;
            }
            return Some(id);
        }
        let (mut id, rest) = self.folders[0]
            .children()
            .filter(|&top| Some(top) != network)
            .filter_map(|top| strip_prefix(path, Path::new(self.name(top))).map(|r| (top, r)))
            .min_by_key(|(_, rest)| rest.len())?;
        for part in rest {
            id = self.live_children_in(lens, id).find(|&c| names_equal(self.name(c), &part))?;
        }
        Some(id)
    }

    /// The deepest entry on the way to the local `path` that the tree
    /// holds (counting everything), and how many parts of the path lie
    /// unknown below it – 0: `path` itself. `None` outside the drives and
    /// in the network.
    pub fn find_nearest(&self, path: &Path) -> Option<(NodeId, usize)> {
        let network = self.network();
        let (mut id, rest) = self.folders[0]
            .children()
            .filter(|&top| Some(top) != network)
            .filter_map(|top| strip_prefix(path, Path::new(self.name(top))).map(|r| (top, r)))
            .min_by_key(|(_, rest)| rest.len())?;
        for (done, part) in rest.iter().enumerate() {
            match self.live_children_in(ALL, id).find(|&c| names_equal(self.name(c), part)) {
                Some(child) => id = child,
                None => return Some((id, rest.len() - done)),
            }
        }
        Some((id, 0))
    }

    /// The node for a path, counting everything ([`ALL`]).
    pub fn find_path(&self, path: &Path) -> Option<NodeId> {
        self.find_path_in(ALL, path)
    }

    /// The entries for many paths, as [`FsTree::find_path`] finds each:
    /// those in one folder in one go – a folder of many thousand entries
    /// is gone through once, not once for each.
    pub fn find_paths(&self, paths: &[PathBuf]) -> Vec<Option<NodeId>> {
        let mut found = vec![None; paths.len()];
        let mut by_dir: HashMap<&Path, Vec<(usize, String)>> = HashMap::new();
        for (ix, path) in paths.iter().enumerate() {
            match (path.parent(), path.file_name()) {
                (Some(dir), Some(name)) => by_dir.entry(dir).or_default().push((ix, name.to_string_lossy().into_owned())),
                _ => found[ix] = self.find_path(path),
            }
        }
        for (dir, names) in by_dir {
            let Some(dir) = self.find_path(dir) else { continue };
            if names.len() < 8 {
                for (ix, name) in names {
                    found[ix] = self.live_children(dir).find(|&c| names_equal(self.name(c), &name));
                }
            } else {
                let children: HashMap<String, NodeId> = self.live_children(dir).map(|c| (name_key(self.name(c)), c)).collect();
                for (ix, name) in names {
                    found[ix] = children.get(&name_key(&name)).copied();
                }
            }
        }
        found
    }

    /// The folders whose own entries were read, each with its last change
    /// as known (seconds since 1970): to compare with the disk when changes
    /// made meanwhile were lost – a folder's time changes when entries come
    /// or go. Removed ones are left out.
    pub fn listed_folders(&self) -> Vec<(NodeId, i64)> {
        self.rows
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, row)| row.folder != NO_FOLDER && !row.removed() && self.folders[row.folder as usize].state != DirState::Pending)
            .map(|(id, row)| (id as NodeId, i64::from(row.modified)))
            .collect()
    }

    /// Like [`FsTree::listed_folders`], only `id` and the folders below it,
    /// the nearest first.
    pub fn listed_folders_below(&self, id: NodeId) -> Vec<(NodeId, i64)> {
        let mut found = Vec::new();
        let mut next = std::collections::VecDeque::from([id]);
        while let Some(dir) = next.pop_front() {
            let row = self.row(dir);
            if row.folder == NO_FOLDER || row.removed() || self.folders[row.folder as usize].state == DirState::Pending {
                continue;
            }
            found.push((dir, i64::from(row.modified)));
            next.extend(self.live_children(dir).filter(|&c| self.row(c).folder != NO_FOLDER));
        }
        found
    }
}

/// How a [`TreeView`] holds the tree: borrowed plainly, or read from the
/// lock the windows and the threads working for them share it in (see
/// [`SharedFsTree`]).
enum Borrowed<'a> {
    Plain(&'a FsTree),
    Read(RwLockReadGuard<'a, FsTree>),
}

impl Deref for Borrowed<'_> {
    type Target = FsTree;

    fn deref(&self) -> &FsTree {
        match self {
            Borrowed::Plain(tree) => tree,
            Borrowed::Read(tree) => tree,
        }
    }
}

/// The tree as one window sees it: with its lens – its exclusions – applied.
/// All a window reads, it reads through this.
pub struct TreeView<'a> {
    tree: Borrowed<'a>,
    lens: LensId,
}

impl<'a> TreeView<'a> {
    /// The view of a tree read from its lock.
    pub fn of_lock(tree: RwLockReadGuard<'a, FsTree>, lens: LensId) -> Self {
        Self { tree: Borrowed::Read(tree), lens }
    }

    /// The lens – the exclusions – this view applies.
    pub fn lens(&self) -> LensId {
        self.lens
    }

    /// The entry `id` as this window sees it.
    pub fn node(&self, id: NodeId) -> Node {
        self.tree.node_in(self.lens, id)
    }

    /// Children that have not been removed or left out by the exclusions.
    pub fn live_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.tree.live_children_in(self.lens, id)
    }

    /// The node for a path, if it has been listed and this view's exclusions leave it in.
    pub fn find_path(&self, path: &Path) -> Option<NodeId> {
        self.tree.find_path_in(self.lens, path)
    }

    /// See [`FsTree::network`].
    pub fn network(&self) -> Option<NodeId> {
        self.tree.network()
    }

    /// See [`FsTree::network_depth`].
    pub fn network_depth(&self, id: NodeId) -> Option<usize> {
        self.tree.network_depth(id)
    }

    /// See [`FsTree::moved`].
    pub fn moved(&self, id: NodeId) -> Option<NodeId> {
        self.tree.moved(id)
    }

    /// Share of the parent's size as this view counts, between 0.0 and 1.0.
    pub fn share_of_parent(&self, id: NodeId) -> f64 {
        self.tree.share_of_parent_in(self.lens, id)
    }

    /// See [`FsTree::name`].
    pub fn name(&self, id: NodeId) -> &str {
        self.tree.name(id)
    }

    /// See [`FsTree::display_name`].
    pub fn display_name(&self, id: NodeId) -> &str {
        self.tree.display_name(id)
    }

    /// See [`FsTree::path`].
    pub fn path(&self, id: NodeId) -> PathBuf {
        self.tree.path(id)
    }

    /// See [`FsTree::ancestors_and_self`].
    pub fn ancestors_and_self(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.tree.ancestors_and_self(id)
    }

    /// See [`FsTree::root`].
    pub fn root(&self) -> NodeId {
        self.tree.root()
    }

    /// Changes with every change of the tree and of this view's exclusions.
    pub fn version(&self) -> u64 {
        self.tree.version + self.own_changes()
    }

    /// Like [`FsTree::structure_version`], and changes with the exclusions.
    pub fn structure_version(&self) -> u64 {
        self.tree.structure + self.own_changes()
    }

    fn own_changes(&self) -> u64 {
        self.tree.lenses.get(self.lens).map_or(0, |l| l.changes)
    }

    /// How far the changes have been seen now (see [`Self::changes_since`]).
    pub fn change_mark(&self) -> ChangeMark {
        ChangeMark { structure: self.tree.structure, lens: self.own_changes() }
    }

    /// What changed in which entries there are since `mark` (see
    /// [`FsTree::changes_since`]); `None` if that cannot be told – too long
    /// ago, or this view's exclusions changed: then look at it all anew.
    pub fn changes_since(&self, mark: ChangeMark) -> Option<Vec<Change>> {
        if mark.lens != self.own_changes() {
            return None;
        }
        self.tree.changes_since(mark.structure)
    }

    /// See [`FsTree::is_complete`].
    pub fn is_complete(&self) -> bool {
        self.tree.is_complete()
    }

    /// See [`FsTree::len`].
    pub fn len(&self) -> usize {
        self.tree.len()
    }

    /// See [`FsTree::is_empty`].
    pub fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }

    /// Entries that could not be read so far.
    pub fn errors(&self) -> u64 {
        self.tree.errors
    }

    /// See [`FsTree::heap_bytes`].
    pub fn heap_bytes(&self) -> usize {
        self.tree.heap_bytes()
    }
}

/// The tree as the windows and the threads working for them share it:
/// read by many at once, changed by the app's thread alone. A thread that
/// reads takes one [`read`](Self::read) for all its work and lets it go
/// when done – never a second one while it holds the first (a change
/// waiting in between would wait for it, and it for the change).
#[derive(Clone, Debug)]
pub struct SharedFsTree(Arc<RwLock<FsTree>>);

// Threads may read it while the app's thread holds it too.
const _: () = {
    const fn shareable<T: Send + Sync>() {}
    shareable::<FsTree>();
};

impl SharedFsTree {
    /// Shares `tree`.
    pub fn new(tree: FsTree) -> Self {
        Self(Arc::new(RwLock::new(tree)))
    }

    /// Reads it; waits only while it is being changed.
    pub fn read(&self) -> RwLockReadGuard<'_, FsTree> {
        self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The tree as the window with `lens` sees it.
    pub fn view(&self, lens: LensId) -> TreeView<'_> {
        TreeView::of_lock(self.read(), lens)
    }

    /// Changes it; waits until those reading it are done.
    pub fn write(&self) -> std::sync::RwLockWriteGuard<'_, FsTree> {
        self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Changes it – unless someone reads it right now: then `None`, at once.
    pub fn try_write(&self) -> Option<std::sync::RwLockWriteGuard<'_, FsTree>> {
        match self.0.try_write() {
            Ok(tree) => Some(tree),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// Tells this tree from others, for caches.
    pub fn key(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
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

/// Whether two names of computers or shares are the same: without case,
/// on every platform (as SMB has it).
fn same_net_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || (!(a.is_ascii() && b.is_ascii()) && a.to_lowercase() == b.to_lowercase())
}

/// A name as [`names_equal`] compares it.
pub(crate) fn name_key(name: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) { name.to_lowercase() } else { name.to_string() }
}

fn names_equal(a: &str, b: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        // Most names are plain ASCII: compared without making copies.
        a.eq_ignore_ascii_case(b) || (!(a.is_ascii() && b.is_ascii()) && a.to_lowercase() == b.to_lowercase())
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Entry;

    /// Threads read the shared tree side by side; a change waits for none
    /// of them when asked with `try_write` – it is turned down instead.
    #[test]
    fn shared_tree_is_read_by_threads() {
        let shared = SharedFsTree::new(FsTree::new([(Path::new("C:\\"), "C:")]));
        let view = shared.view(ALL);
        let other = shared.clone();
        let names = std::thread::spawn(move || other.view(ALL).name(1).to_string()).join().unwrap();
        assert_eq!(names, view.name(1));
        assert!(shared.try_write().is_none(), "turned down while a view reads");
        drop(view);
        assert!(shared.try_write().is_some(), "taken once nobody reads");
        assert_eq!(shared.key(), shared.clone().key());
    }

    /// Names are found in any case on Windows and macOS – on Linux only as
    /// they are.
    const IGNORES_CASE: bool = cfg!(any(windows, target_os = "macos"));

    fn file(name: &str, size: u64) -> Entry {
        Entry { name: name.into(), kind: NodeKind::File, size, allocated: size.div_ceil(4096) * 4096, compressed: false, modified: 0, created: 0, subdir: None }
    }

    fn dir(name: &str, token: DirToken) -> Entry {
        Entry { name: name.into(), kind: NodeKind::Dir, size: 0, allocated: 0, compressed: false, modified: 0, created: 0, subdir: Some(token) }
    }

    #[test]
    fn grows_and_completes_in_any_order() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        assert_eq!(tree.display_name(1), "System");
        assert!(!tree.is_complete());

        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), dir("b", 2), file("f", 10)], errors: 0, relist: false });
        assert_eq!(tree.node(0).size, 10);
        assert_eq!(tree.node(1).state, DirState::Listed);

        // b before a: order across directories does not matter.
        tree.apply(Listing { token: 2, entries: vec![file("g", 5)], errors: 1, relist: false });
        let b = tree.find_path(&Path::new(root_path).join(if IGNORES_CASE { "B" } else { "b" })).unwrap();
        assert!(tree.node(b).is_complete());
        assert!(tree.node(b).has_errors);
        assert!(!tree.is_complete());

        tree.apply(Listing { token: 1, entries: vec![dir("deep", 3)], errors: 0, relist: false });
        tree.apply(Listing { token: 3, entries: vec![file("x", 100), file("y", 1)], errors: 0, relist: false });

        assert!(tree.is_complete());
        let r = tree.node(0);
        assert_eq!((r.size, r.files, r.dirs), (116, 4, 3));
        assert_eq!(tree.errors, 1);
        let deep = tree.find_path(&Path::new(root_path).join("a").join("deep")).unwrap();
        assert_eq!(tree.node(deep).size, 101);
        assert_eq!(tree.path(deep), Path::new(root_path).join("a").join("deep"));

        // A repeated listing is ignored.
        let version = tree.version();
        tree.apply(Listing { token: 3, entries: vec![file("z", 1)], errors: 0, relist: false });
        assert_eq!(tree.version(), version);

        // Rename and remove after the scan.
        let x = tree.find_path(&Path::new(root_path).join("a").join("deep").join("x")).unwrap();
        tree.rename(x, "renamed");
        assert_eq!(tree.name(x), "renamed");
        tree.remove(x);
        assert_eq!(tree.node(deep).size, 1);
        assert_eq!((tree.node(0).size, tree.node(0).files), (16, 3));
        assert!(tree.live_children(deep).all(|c| c != x));

        // How far the tree knows a path: all of it, up to a folder, not at all.
        let path = |p: &str| Path::new(root_path).join(p);
        assert_eq!(tree.find_nearest(&path("a/deep/y")), tree.find_path(&path("a/deep/y")).map(|y| (y, 0)));
        assert_eq!(tree.find_nearest(&path(if IGNORES_CASE { "A/deep/neu/tief.txt" } else { "a/deep/neu/tief.txt" })), Some((deep, 2)));
        assert_eq!(tree.find_nearest(&path("a/deep/x")), Some((deep, 1)), "removed: not known");
        assert_eq!(tree.find_nearest(Path::new(if cfg!(windows) { "Q:\\x" } else { "relative" })), None);

        // Every folder read, the drive too; files are not folders.
        let mut listed: Vec<NodeId> = tree.listed_folders().into_iter().map(|(id, _)| id).collect();
        listed.sort_unstable();
        let a = tree.find_path(&path("a")).unwrap();
        assert_eq!(listed, [1, a, b, deep]);
        // Below one folder only, the nearest first.
        let below: Vec<NodeId> = tree.listed_folders_below(a).into_iter().map(|(id, _)| id).collect();
        assert_eq!(below, [a, deep]);
        assert_eq!(tree.listed_folders_below(1)[0].0, 1);
        assert_eq!(tree.listed_folders_below(1).len(), 4);
        // Its time as found on disk: kept, and the newest change above it.
        tree.set_folder_time(deep, 1_800_000_000);
        assert!(tree.listed_folders().contains(&(deep, 1_800_000_000)));
        assert_eq!(tree.node(0).newest, 1_800_000_000);
    }

    /// A folder with a `.git` entry (folder, or file for worktrees) is a
    /// repository; reading it again finds out anew.
    #[test]
    fn marks_git_repositories() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("projekt", 1), dir("worktree", 2), dir("andere", 3)], errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![dir(".git", 4), file("main.rs", 1)], errors: 0, relist: false });
        tree.apply(Listing { token: 2, entries: vec![file(".git", 1)], errors: 0, relist: false });
        tree.apply(Listing { token: 3, entries: vec![file("git.txt", 1)], errors: 0, relist: false });
        tree.apply(Listing { token: 4, entries: Vec::new(), errors: 0, relist: false });
        let find = |name: &str| tree.find_path(&Path::new(root_path).join(name)).unwrap();
        let (projekt, worktree, andere) = (find("projekt"), find("worktree"), find("andere"));
        assert!(tree.node(projekt).repository && tree.node(worktree).repository && !tree.node(andere).repository);
        assert!(!tree.node(1).repository);

        let token = tree.reset_dir(worktree).unwrap();
        assert!(!tree.node(worktree).repository);
        tree.apply(Listing { token, entries: vec![file("readme", 1)], errors: 0, relist: false });
        assert!(!tree.node(worktree).repository);
    }

    /// Listed again with something new, a folder gets a new block once, with
    /// room kept free behind its entries; what comes next goes there and
    /// nothing moves – until the room is used up.
    #[test]
    fn what_comes_next_fits_in_without_moving() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let root = Path::new(root_path);
        let mut tree = FsTree::new([(root, "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), file("f", 10)], errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![file("x", 5)], errors: 0, relist: false });
        let a = tree.find_path(&root.join("a")).unwrap();
        let mut names: Vec<(String, u64)> = vec![("x".into(), 5)];
        let relist = |tree: &mut FsTree, names: &[(String, u64)]| {
            let a = tree.find_path(&root.join("a")).unwrap();
            let token = tree.relist_token(a).unwrap();
            tree.apply(Listing { token, entries: names.iter().map(|(n, s)| file(n, *s)).collect(), errors: 0, relist: true });
        };

        names.push(("n1".into(), 1));
        relist(&mut tree, &names);
        let x = tree.find_path(&root.join("a").join("x")).unwrap();
        assert!(tree.moved(a).is_none(), "a itself stays");
        let rows = tree.rows.len();

        // Into the room kept free: no row moves, no row is added.
        for i in 2..=SPARE_MIN + 1 {
            names.push((format!("n{i}"), 1));
            relist(&mut tree, &names);
        }
        assert_eq!(tree.rows.len(), rows, "the new ones went into the room kept free");
        assert_eq!(tree.find_path(&root.join("a").join("x")), Some(x), "x stayed where it was");
        assert!(tree.moved(x).is_none());
        assert_eq!(tree.node(a).children().count(), SPARE_MIN + 2);
        assert_eq!((tree.node(0).size, tree.node(0).files), (10 + 5 + SPARE_MIN as u64 + 1, SPARE_MIN as u64 + 3));

        // Gone, and one more than there is room for: a new block.
        names.retain(|(n, _)| n != "n1");
        names.push(("noch einer".into(), 7));
        relist(&mut tree, &names);
        let moved_x = tree.find_path(&root.join("a").join("x")).unwrap();
        assert_eq!(tree.moved(x), Some(moved_x));
        assert!(tree.find_path(&root.join("a").join("n1")).is_none());
        assert!(tree.find_path(&root.join("a").join("noch einer")).is_some());
        assert_eq!((tree.node(0).size, tree.node(0).files), (10 + 5 + SPARE_MIN as u64 + 7, SPARE_MIN as u64 + 3));
        assert!(tree.is_complete());
    }

    /// A folder and one in it listed again at once (undo moved a file out
    /// of it, say): the outer listing comes first with something new, so
    /// the inner folder moves to a new row – its listing still counts.
    #[test]
    fn a_folder_listed_again_inside_one_listed_again() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let root = Path::new(root_path);
        let known = |name: &str| Entry { subdir: None, ..dir(name, 0) };
        let mut tree = FsTree::new([(root, "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("a", 1)], errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![file("x", 5)], errors: 0, relist: false });
        let (top, a) = (tree.find_path(root).unwrap(), tree.find_path(&root.join("a")).unwrap());

        let outer = tree.relist_token(top).unwrap();
        let inner = tree.relist_token(a).unwrap();
        tree.apply(Listing { token: outer, entries: vec![known("a"), file("x", 5)], errors: 0, relist: true });
        assert_ne!(tree.find_path(&root.join("a")), Some(a), "a moved to a new row");
        tree.apply(Listing { token: inner, entries: Vec::new(), errors: 0, relist: true });

        assert!(tree.find_path(&root.join("a").join("x")).is_none(), "x left a");
        assert!(tree.find_path(&root.join("x")).is_some());
        assert_eq!((tree.node(0).size, tree.node(0).files), (5, 1));
        assert!(tree.relisting.is_empty());
    }

    #[test]
    fn reset_dir_reopens_ancestors_and_accepts_a_new_listing() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), file("f", 10)], errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![file("old", 5)], errors: 0, relist: false });
        assert!(tree.is_complete());
        let a = tree.find_path(&Path::new(root_path).join("a")).unwrap();

        let token = tree.reset_dir(a).unwrap();
        assert!(!tree.is_complete());
        assert_eq!(tree.node(0).size, 10);
        assert!(tree.find_path(&Path::new(root_path).join("a").join("old")).is_none());
        assert!(tree.reset_dir(a).is_none(), "already pending");

        tree.apply(Listing { token, entries: vec![file("new", 7), file("new2", 1)], errors: 0, relist: false });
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
        tree.apply(Listing { token: 0, entries: vec![at(dir("a", 1), 100), at(file("f", 1), 500)], errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![at(file("new", 1), 900), at(file("old", 1), 50)], errors: 0, relist: false });
        let a = tree.find_path(&Path::new(root_path).join("a")).unwrap();
        assert_eq!(tree.node(a).modified, 100);
        assert_eq!(tree.node(a).newest, 900);
        assert_eq!(tree.node(1).newest, 900);
        assert_eq!(tree.node(0).newest, 900);
        let f = tree.find_path(&Path::new(root_path).join("f")).unwrap();
        assert_eq!(tree.node(f).newest, 500);
    }

    /// Many paths at once, found as each alone: in a folder with many of
    /// them (in one go) and with few, in any spelling where names ignore
    /// case – where they do not, only as they are.
    #[test]
    fn many_paths_at_once() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        let mut entries: Vec<Entry> = (0..20).map(|i| file(&format!("f{i}.txt"), 1)).collect();
        entries.push(dir("sub", 1));
        tree.apply(Listing { token: 0, entries, errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![file("ä.txt", 1)], errors: 0, relist: false });
        let path = |p: &str| Path::new(root_path).join(p);
        let spelled = |name: &str| if IGNORES_CASE { name.to_uppercase() } else { name.to_string() };
        let mut paths: Vec<PathBuf> = (0..20).map(|i| path(&spelled(&format!("f{i}.txt")))).collect();
        paths.extend([path("fehlt.txt"), path("sub/Ä.txt"), path(&spelled("sub")), path("sub/nein"), PathBuf::from(root_path)]);
        paths.extend((0..10).map(|i| path(&format!("F{i}.txt"))));
        let each: Vec<Option<NodeId>> = paths.iter().map(|p| tree.find_path(p)).collect();
        assert_eq!(tree.find_paths(&paths), each);
        assert!(each[..20].iter().all(Option::is_some) && each[20].is_none() && each[22].is_some());
        assert_eq!(each[21].is_some(), IGNORES_CASE, "Ä is ä where names ignore case");
        assert!(each[25..].iter().all(|f| f.is_some() == IGNORES_CASE), "F is f where names ignore case");
    }

    /// A folder listed again: what is gone goes, what is new comes (its
    /// folders to be scanned), known folders keep what lies below them –
    /// also while that is still being scanned – and every total adds up,
    /// with and without exclusions.
    #[test]
    fn listing_a_folder_again() {
        use crate::search::Exclusions;
        const OWN: LensId = 1;
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let at = |t: &FsTree, p: &str| t.find_path(&Path::new(root_path).join(p));
        let known = |name: &str| Entry { name: name.into(), kind: NodeKind::Dir, size: 0, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None };
        let totals = |t: &FsTree, lens: LensId| {
            let n = t.view(lens).node(0);
            (n.size, n.files, n.dirs)
        };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        // Tokens a scan hands out come from the tree's counter.
        tree.next_token.store(100, Ordering::Relaxed);
        tree.set_exclusions(OWN, Some(&Exclusions { extensions: vec!["log".into()], ..Default::default() }));
        let entries = vec![dir("done", 1), dir("busy", 2), file("f", 10), file("gone", 4), file("a.log", 3)];
        tree.apply(Listing { token: 0, entries, errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![file("x", 100)], errors: 0, relist: false });
        // "busy" is still being scanned.
        let (top, done, busy) = (1, at(&tree, "done").unwrap(), at(&tree, "busy").unwrap());
        assert_eq!(tree.node(top).state, DirState::Listed);
        assert_eq!(tree.relist_token(busy), None, "its listing is still to come");

        // The same entries, one gone, one grown: the rows stay.
        let token = tree.relist_token(top).unwrap();
        let entries = vec![known("done"), known("busy"), file("f", 12), file("a.log", 3)];
        tree.apply(Listing { token, entries, errors: 0, relist: true });
        assert_eq!(at(&tree, "done"), Some(done));
        assert_eq!(tree.moved(done), None);
        assert!(at(&tree, "gone").is_none());
        assert_eq!(tree.node(top).size, 115);

        // Something new: everything moves along.
        let token = tree.relist_token(top).unwrap();
        let entries = vec![known("done"), known("busy"), file("f", 12), file("a.log", 3), file("b.log", 7), dir("new", 200)];
        tree.apply(Listing { token, entries, errors: 0, relist: true });
        let (moved_done, moved_busy) = (tree.moved(done).unwrap(), tree.moved(busy).unwrap());
        assert_eq!(at(&tree, "done"), Some(moved_done));
        assert!(tree.node(done).removed);
        assert_eq!(tree.node(moved_done).size, 100, "what is known below stays");
        assert_eq!(tree.node(top).state, DirState::Listed);

        // The listings still to come land in the moved folder and the new one.
        tree.apply(Listing { token: 2, entries: vec![file("y", 1000)], errors: 0, relist: false });
        assert!(!tree.is_complete(), "waits for the new folder");
        tree.apply(Listing { token: 200, entries: vec![file("z", 2), file("z.log", 9)], errors: 0, relist: false });
        assert!(tree.is_complete());
        assert_eq!(tree.node(moved_busy).size, 1000);
        assert_eq!(totals(&tree, ALL), (1133, 7, 3));
        assert_eq!(totals(&tree, OWN), (1114, 4, 3), "without the .log files");

        // As counted afresh.
        let (all, own) = (totals(&tree, ALL), totals(&tree, OWN));
        tree.recount(OWN);
        tree.recount(ALL);
        assert_eq!((totals(&tree, ALL), totals(&tree, OWN)), (all, own));
    }

    #[test]
    fn exclusions_hide_entries_and_their_sizes() {
        use crate::search::Exclusions;
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let listings = || {
            vec![
                Listing { token: 0, entries: vec![dir("src", 1), dir("node_modules", 2), file("a.log", 50), file("b.txt", 5)], errors: 0, relist: false },
                Listing { token: 1, entries: vec![file("main.rs", 10), file("old.log", 7)], errors: 0, relist: false },
                Listing { token: 2, entries: vec![dir("deep", 3), file("x.js", 1000)], errors: 0, relist: false },
                Listing { token: 3, entries: vec![file("y.js", 2000)], errors: 0, relist: false },
            ]
        };
        let exclusions = Exclusions {
            extensions: vec!["log".into()],
            folders: vec!["node_modules".into()],
            ..Default::default()
        };
        // The window's lens.
        const OWN: LensId = 1;
        let totals = |t: &FsTree, lens: LensId| {
            let root = t.view(lens).node(0);
            (root.size, root.files, root.dirs)
        };

        // Filter set before the scan: entries are filtered as they arrive.
        let mut early = FsTree::new([(Path::new(root_path), "System")]);
        early.set_exclusions(OWN, Some(&exclusions));
        listings().into_iter().for_each(|l| early.apply(l));
        assert!(early.is_complete());
        assert_eq!(totals(&early, OWN), (15, 2, 1));
        assert_eq!(totals(&early, ALL), (3072, 6, 3), "all of it, for windows without exclusions");

        // Filter set after the scan: recount gives the same.
        let mut late = FsTree::new([(Path::new(root_path), "System")]);
        listings().into_iter().for_each(|l| late.apply(l));
        assert_eq!(totals(&late, OWN), (3072, 6, 3), "no exclusions yet: everything");
        late.set_exclusions(OWN, Some(&exclusions));
        assert_eq!(totals(&late, OWN), (15, 2, 1));
        {
            let view = late.view(OWN);
            let names: Vec<_> = view.live_children(1).map(|c| view.name(c).to_string()).collect();
            assert_eq!(names, ["src", "b.txt"]);
            let src = view.find_path(&Path::new(root_path).join("src")).unwrap();
            assert_eq!(view.node(src).size, 10);
            assert!(view.find_path(&Path::new(root_path).join("node_modules")).is_none());
        }
        assert!(late.find_path(&Path::new(root_path).join("node_modules")).is_some(), "there for the others");

        // Removing a hidden entry changes nothing; a visible one is subtracted.
        let hidden_log = late.node(1).children().find(|&c| late.name(c) == "a.log").unwrap();
        late.remove(hidden_log);
        assert_eq!(totals(&late, OWN), (15, 2, 1));
        assert_eq!(totals(&late, ALL), (3022, 5, 3));

        // Clearing the filter brings everything back.
        late.set_exclusions(OWN, None);
        assert_eq!(totals(&late, OWN), (3022, 5, 3));

        // A size range: only files from 100 bytes on count, in every folder.
        let sizes = Exclusions { min_size: Some(100), ..Default::default() };
        late.set_exclusions(OWN, Some(&sizes));
        assert_eq!(totals(&late, OWN), (3000, 2, 3));
        let view = late.view(OWN);
        let node_modules = view.node(1).children().find(|&c| view.name(c) == "node_modules").unwrap();
        assert_eq!(view.node(node_modules).files, 2);
        let src = view.node(1).children().find(|&c| view.name(c) == "src").unwrap();
        assert_eq!(view.node(src).files, 0);
    }

    /// Exclusions worked out reading only (as a thread does) and given to
    /// the lens then come to the same as set at once; worked out before the
    /// tree changed, they are not taken.
    #[test]
    fn exclusions_counted_aside_and_taken() {
        use crate::search::Exclusions;
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), file("x.log", 50), file("y.txt", 5)], errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![file("z.log", 7), file("w.txt", 70)], errors: 0, relist: false });
        const OWN: LensId = 1;
        let size = |tree: &FsTree| tree.view(OWN).node(0).size;
        let logs = Exclusions { extensions: vec!["log".into()], ..Default::default() };
        let counted = tree.count_without(Some(&logs));
        assert_eq!(size(&tree), 132, "nothing taken yet");
        assert!(tree.take_counted(OWN, counted));
        assert_eq!(size(&tree), 75);
        assert!(tree.view(OWN).find_path(&Path::new(root_path).join("x.log")).is_none());
        let mut at_once = FsTree::new([(Path::new(root_path), "System")]);
        at_once.apply(Listing { token: 0, entries: vec![dir("a", 1), file("x.log", 50), file("y.txt", 5)], errors: 0, relist: false });
        at_once.apply(Listing { token: 1, entries: vec![file("z.log", 7), file("w.txt", 70)], errors: 0, relist: false });
        at_once.set_exclusions(OWN, Some(&logs));
        let a = Path::new(root_path).join("a");
        let node = |tree: &FsTree| {
            let view = tree.view(OWN);
            let node = view.node(view.find_path(&a).unwrap());
            (node.size, node.files, node.dirs)
        };
        assert_eq!(node(&tree), node(&at_once));

        // Worked out, then the tree changed: not taken.
        let counted = tree.count_without(None);
        let w = tree.find_path(&a.join("w.txt")).unwrap();
        tree.update_file(w, 100, 0, false, 0);
        assert!(!tree.take_counted(OWN, counted));
        assert_eq!(size(&tree), 105, "still without the .log files");
        let counted = tree.count_without(None);
        assert!(tree.take_counted(OWN, counted));
        assert_eq!(size(&tree), 162);
    }

    /// A folder or file given by its whole path: only that one is left
    /// out, not others of the same name – set before the scan (as the
    /// entries come), after it (counted afresh) and for folders named on
    /// demand (shares of the network) alike.
    #[test]
    fn exclusions_by_whole_paths() {
        use crate::search::{ExclusionKind, Exclusions};
        let root = Path::new(if cfg!(windows) { "C:\\" } else { "/" });
        let listings = || {
            vec![
                Listing { token: 0, entries: vec![dir("daten", 1), dir("anders", 2)], errors: 0, relist: false },
                Listing { token: 1, entries: vec![dir("cache", 3), file("notiz.txt", 10)], errors: 0, relist: false },
                Listing { token: 2, entries: vec![dir("cache", 4), file("notiz.txt", 20)], errors: 0, relist: false },
                Listing { token: 3, entries: vec![file("x.bin", 100)], errors: 0, relist: false },
                Listing { token: 4, entries: vec![file("y.bin", 200)], errors: 0, relist: false },
            ]
        };
        let mut exclusions = Exclusions::default();
        // As typed: the case and the separators the user's.
        exclusions.add(ExclusionKind::Folder, root.join("Daten").join("CACHE").to_string_lossy().replace('\\', "/"));
        exclusions.add(ExclusionKind::File, root.join("daten").join("Notiz.txt").to_string_lossy().into_owned());
        const OWN: LensId = 1;
        let totals = |t: &FsTree, lens: LensId| {
            let root = t.view(lens).node(0);
            (root.size, root.files, root.dirs)
        };
        let seen = |t: &FsTree, path: &[&str]| t.view(OWN).find_path(&path.iter().fold(root.to_path_buf(), |p, part| p.join(part))).is_some();

        let mut early = FsTree::new([(root, "System")]);
        early.set_exclusions(OWN, Some(&exclusions));
        listings().into_iter().for_each(|l| early.apply(l));
        let mut late = FsTree::new([(root, "System")]);
        listings().into_iter().for_each(|l| late.apply(l));
        late.set_exclusions(OWN, Some(&exclusions));
        for tree in [&early, &late] {
            assert_eq!(totals(tree, ALL), (330, 4, 4));
            assert_eq!(totals(tree, OWN), (220, 2, 3), "without daten/cache and daten/notiz.txt");
            assert!(!seen(tree, &["daten", "cache"]) && !seen(tree, &["daten", "cache", "x.bin"]) && !seen(tree, &["daten", "notiz.txt"]));
            assert!(seen(tree, &["anders", "cache", "y.bin"]) && seen(tree, &["anders", "notiz.txt"]), "others of the same names");
        }

        // A share given by its path.
        let mut tree = FsTree::with_on_demand([(root, "System")], [(Path::new(NETWORK), "Network", true)]);
        tree.set_exclusions(OWN, Some(&Exclusions { folders: vec![r"\\nas\Fotos".into()], ..Default::default() }));
        tree.apply(Listing { token: 0, entries: vec![file("f", 1)], errors: 0, relist: false });
        let network = tree.network().unwrap();
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let computers = tree.add_on_demand(network, &names(&["NAS", "PC"]));
        let nas = tree.add_on_demand(computers[0], &names(&["Daten", "Fotos"]));
        let pc = tree.add_on_demand(computers[1], &names(&["Fotos"]));
        let view = tree.view(OWN);
        let shown: Vec<_> = [nas[0], nas[1], pc[0]].iter().map(|&s| view.live_children(view.node(s).parent).any(|c| c == s)).collect();
        assert_eq!(shown, [true, false, true], "only that share");
    }

    /// Two windows, each with exclusions of its own, and one without: each
    /// sees its own totals, also while the tree changes; a gone window's
    /// lens gives its room back.
    #[test]
    fn every_window_its_own_exclusions() {
        use crate::search::Exclusions;
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        let (logs, videos) = (1, 2);
        tree.set_exclusions(logs, Some(&Exclusions { extensions: vec!["log".into()], ..Default::default() }));
        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), file("x.log", 50), file("y.mp4", 500)], errors: 0, relist: false });
        tree.set_exclusions(videos, Some(&Exclusions { extensions: vec!["mp4".into()], ..Default::default() }));
        tree.apply(Listing { token: 1, entries: vec![file("z.log", 7), file("w.mp4", 70), file("v.txt", 1)], errors: 0, relist: false });
        let size = |tree: &FsTree, lens: LensId| tree.view(lens).node(0).size;
        assert_eq!((size(&tree, ALL), size(&tree, logs), size(&tree, videos)), (628, 571, 58));
        // On the drive: every file one cluster of 4 KiB here.
        let on_disk = |tree: &FsTree| [ALL, logs, videos].map(|lens| tree.view(lens).node(0).allocated / 4096);
        assert_eq!(on_disk(&tree), [5, 3, 3]);

        let a = tree.find_path(&Path::new(root_path).join("a")).unwrap();
        let w = tree.find_path(&Path::new(root_path).join("a").join("w.mp4")).unwrap();
        tree.update_file(w, 100, 8192, false, 0);
        assert_eq!((size(&tree, ALL), size(&tree, logs), size(&tree, videos)), (658, 601, 58));
        assert_eq!(on_disk(&tree), [6, 4, 3]);
        tree.remove(a);
        assert_eq!((size(&tree, ALL), size(&tree, logs), size(&tree, videos)), (550, 500, 50));
        assert_eq!(on_disk(&tree), [2, 1, 1]);
        assert!(tree.view(videos).find_path(&Path::new(root_path).join("y.mp4")).is_none());
        assert!(tree.view(logs).find_path(&Path::new(root_path).join("y.mp4")).is_some());

        let before = tree.heap_bytes();
        let version = tree.view(videos).version();
        tree.drop_lens(videos);
        assert!(tree.heap_bytes() < before, "its room given back");
        assert_ne!(tree.view(videos).version(), version);
        assert_eq!(size(&tree, videos), 550, "without exclusions: everything");
    }

    #[test]
    fn removing_a_pending_dir_lets_the_parent_complete() {
        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        tree.apply(Listing { token: 0, entries: vec![dir("a", 1), file("f", 10)], errors: 0, relist: false });
        let a = tree.find_path(&Path::new(root_path).join("a")).unwrap();
        tree.remove(a);
        assert!(tree.is_complete());
        // Its listing arriving later changes nothing.
        tree.apply(Listing { token: 1, entries: vec![file("late", 99)], errors: 0, relist: false });
        assert_eq!(tree.node(0).size, 10);
    }

    /// A file takes one row of 40 bytes, a folder 20 bytes more and 24 for
    /// its totals;
    /// once the scan is complete the tables hold no spare room.
    #[test]
    fn rows_stay_small() {
        assert_eq!(std::mem::size_of::<Row>(), 40);
        assert_eq!(std::mem::size_of::<Folder>(), 20);
        assert_eq!(std::mem::size_of::<Totals>(), 24);

        let root_path = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::new([(Path::new(root_path), "System")]);
        let mut entries = vec![dir("a", 1)];
        entries.extend((0..5000).map(|i| file(&format!("datei-{i}.txt"), i)));
        tree.apply(Listing { token: 0, entries, errors: 0, relist: false });
        tree.apply(Listing { token: 1, entries: vec![file("x", 1)], errors: 0, relist: false });
        assert!(tree.is_complete());
        assert_eq!(tree.rows.capacity(), tree.rows.len(), "given back");
        assert_eq!(tree.names.capacity(), tree.names.len());
        let per_entry = tree.heap_bytes() as f64 / tree.len() as f64;
        assert!(per_entry < 56.0, "{per_entry} bytes per entry");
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
        tree.apply(Listing { token: 0, entries: vec![at(file("alt", 1), -5, -1), at(file("fern", 1), i64::MAX, 1_700_000_000)], errors: 0, relist: false });
        let (alt, fern) = (2, 3);
        assert_eq!((tree.node(alt).modified, tree.node(alt).created), (0, 0));
        assert_eq!((tree.node(fern).modified, tree.node(fern).created), (i64::from(u32::MAX), 1_700_000_000));
        assert_eq!(tree.node(fern).newest, tree.node(fern).modified);
        tree.update_file(alt, 7, 4096, true, 1_800_000_000);
        assert_eq!((tree.node(alt).size, tree.node(alt).newest), (7, 1_800_000_000));
        assert!(tree.node(alt).compressed && !tree.node(fern).compressed);
        assert_eq!(tree.node(0).size, 8);
    }

    /// Network drives and the network wait to be opened; the network's
    /// computers and shares come in by name (with the computers already
    /// there moving along), its folders one level at a time, and UNC paths
    /// find them – with the totals adding up, with and without exclusions.
    #[test]
    fn the_network_is_read_when_opened() {
        use crate::search::Exclusions;
        const OWN: LensId = 1;
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let system = if cfg!(windows) { "C:\\" } else { "/" };
        let mut tree = FsTree::with_on_demand(
            [(Path::new(system), "System")],
            [(Path::new("Z:\\"), "(Z:) Daten (\\\\NAS)", false), (Path::new(NETWORK), "Network", true)],
        );
        tree.set_exclusions(OWN, Some(&Exclusions { extensions: vec!["log".into()], ..Default::default() }));
        let (drive, network) = (2, 3);
        assert_eq!(tree.network(), Some(network));
        assert_eq!((tree.display_name(drive), tree.display_name(network)), ("(Z:) Daten (\\\\NAS)", "Network"));
        let z = tree.node(drive);
        assert!(z.on_demand && !z.shallow && z.state == DirState::Pending);
        assert!(tree.node(network).on_demand && tree.node(network).shallow);
        // Only the scanned drive is waited for.
        tree.apply(Listing { token: 0, entries: vec![file("f", 1)], errors: 0, relist: false });
        assert!(tree.is_complete());

        // Computers by name: the network counts as read now.
        let found = tree.add_on_demand(network, &names(&["NAS", "pc"]));
        assert_eq!(found.len(), 2);
        assert!(!tree.node(network).on_demand && tree.node(network).is_complete());
        let nas = found[0];
        assert!(tree.node(nas).on_demand && tree.node(nas).shallow && tree.node(nas).state == DirState::Pending);
        assert_eq!(tree.node(network).dirs, 2);
        // One more (the case of known names does not count): the others move.
        let version = tree.structure_version();
        let again = tree.add_on_demand(network, &names(&["nas", "Alpha"]));
        assert!(tree.structure_version() > version);
        let moved = tree.moved(nas).expect("NAS moved along");
        assert_eq!(again[0], moved);
        assert_eq!(tree.name(moved), "NAS");
        assert!(tree.node(nas).removed && !tree.node(moved).removed);
        assert_eq!(tree.live_children(network).count(), 3);
        assert_eq!(tree.node(network).dirs, 3);
        // Nothing new: nothing changes.
        let version = tree.structure_version();
        assert_eq!(tree.add_on_demand(network, &names(&["ALPHA"])), [again[1]]);
        assert_eq!(tree.structure_version(), version);
        let nas = moved;

        // Its shares, then one of them opened: the folders above wait for it.
        let shares = tree.add_on_demand(nas, &names(&["Daten", "Fotos"]));
        let daten = shares[0];
        assert!(tree.node(nas).is_complete() && tree.is_complete());
        let token = tree.list_on_demand(daten).expect("read now");
        assert_eq!(tree.list_on_demand(daten), None, "asked for already");
        assert!(!tree.node(daten).on_demand && !tree.is_complete());
        assert_eq!(tree.node(network).state, DirState::Listed);
        // Its own entries; its folder waits to be opened in turn.
        let entries = vec![
            Entry { name: "Sub".into(), kind: NodeKind::Dir, size: 0, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None },
            file("a.txt", 5),
            file("x.log", 7),
        ];
        tree.apply(Listing { token, entries, errors: 0, relist: false });
        assert!(tree.is_complete());
        let sub = tree.live_children(daten).find(|&c| tree.name(c) == "Sub").unwrap();
        assert!(tree.node(sub).on_demand && tree.node(sub).shallow);
        assert_eq!((tree.node(network).size, tree.node(network).files), (12, 2));
        assert_eq!(tree.view(OWN).node(network).size, 5);

        // UNC paths, written any way – computers and shares in any case;
        // the folders in them as names are found on this system.
        let at = |p: &str| tree.find_path(Path::new(p));
        assert_eq!(at(r"\\nas\daten\Sub"), Some(sub));
        assert_eq!(at(r"\\nas\daten\sub").is_some(), IGNORES_CASE);
        assert_eq!(at("//NAS/Daten/"), Some(daten));
        assert_eq!(at(r"\\?\UNC\nas\fotos"), Some(shares[1]));
        assert_eq!((at(r"\\NAS"), at(r"\\")), (Some(nas), Some(network)));
        assert_eq!(at(r"\\nas\nix"), None);
        assert_eq!(at(r"\\unbekannt"), None);
        assert_eq!(at(r"\NAS"), None, "not the network");
        assert_eq!(
            [network, nas, daten, sub].map(|n| tree.network_depth(n)),
            [Some(0), Some(1), Some(2), Some(3)]
        );
        assert_eq!(tree.network_depth(1), None);
        if cfg!(windows) {
            assert_eq!(tree.path(sub), Path::new(r"\\NAS\Daten\Sub"));
            assert_eq!(tree.path(nas), Path::new(r"\\NAS"));
        }

        // The network drive: read whole once opened.
        let token = tree.list_on_demand(drive).unwrap();
        tree.apply(Listing { token, entries: vec![dir("inner", 900), file("b", 2)], errors: 0, relist: false });
        let inner = tree.live_children(drive).next().unwrap();
        assert!(!tree.node(inner).on_demand, "a listing comes for it");
        assert!(!tree.is_complete());
        tree.apply(Listing { token: 900, entries: vec![file("c", 3)], errors: 0, relist: false });
        assert!(tree.is_complete());

        // Deleted before ever opened: nobody waited for it, the folders
        // above go on as they were. Then one opened and deleted while it
        // is read: they stop waiting for it.
        let alpha = again[1];
        tree.remove(sub);
        tree.remove(shares[1]);
        assert!(tree.is_complete());
        let beta = tree.add_on_demand(alpha, &names(&["Beta"]))[0];
        tree.list_on_demand(beta).unwrap();
        assert!(!tree.is_complete());
        tree.remove(beta);
        assert!(tree.is_complete());
        assert_eq!(tree.node(alpha).state, DirState::Complete);

        // Totals counted as they came are those counted anew.
        let counted = |t: &FsTree, lens: LensId| [0, network, nas, daten, drive].map(|n| {
            let n = t.view(lens).node(n);
            (n.size, n.files, n.dirs)
        });
        let (all, own) = (counted(&tree, ALL), counted(&tree, OWN));
        tree.set_exclusions(OWN, Some(&Exclusions { extensions: vec!["log".into()], ..Default::default() }));
        tree.set_exclusions(OWN, Some(&Exclusions { extensions: vec!["log".into()], ..Default::default() }));
        assert_eq!(counted(&tree, OWN), own);
        assert_eq!(counted(&tree, ALL), all);
    }

    /// The network's paths are `\\server\share\…` on every platform; a
    /// share read somewhere else (Linux: where GVfs mounted it) has its
    /// folders' paths there, and paths there lead back to them. Names of
    /// computers and shares count without case everywhere.
    #[test]
    fn a_share_read_somewhere_else() {
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let mut tree = FsTree::with_on_demand([], [(Path::new(NETWORK), "Network", true)]);
        let network = tree.network().unwrap();
        let nas = tree.add_on_demand(network, &names(&["NAS"]))[0];
        assert_eq!(tree.add_on_demand(network, &names(&["nas"])), [nas], "the same computer");
        let shares = tree.add_on_demand(nas, &names(&["Daten", "Fotos"]));
        let (daten, fotos) = (shares[0], shares[1]);
        let token = tree.list_on_demand(daten).unwrap();
        tree.apply(Listing {
            token,
            entries: vec![
                Entry { name: "Projekte".into(), kind: NodeKind::Dir, size: 0, allocated: 0, compressed: false, modified: 0, created: 0, subdir: None },
                file("a.txt", 5),
            ],
            errors: 0,
            relist: false,
        });
        let projekte = tree.find_path(Path::new(r"\\NAS\Daten\Projekte")).unwrap();
        assert_eq!(tree.path(nas), Path::new(r"\\NAS"));
        assert_eq!(tree.path(projekte), Path::new(r"\\NAS\Daten\Projekte"));
        assert_eq!(tree.find_path(Path::new(r"\\nas\daten\Projekte")), Some(projekte));
        assert_eq!(tree.share_mount("nas", "daten"), None);

        let mount = std::env::temp_dir().join("gvfs").join("smb-share:server=nas,share=daten");
        tree.set_share_mount("Nas", "DATEN", mount.clone());
        assert_eq!(tree.share_mount("NAS", "Daten"), Some(mount.as_path()));
        assert_eq!(tree.path(daten), mount);
        assert_eq!(tree.path(projekte), mount.join("Projekte"));
        let a = tree.find_path(&mount.join("a.txt")).expect("found by where it is read");
        assert_eq!(tree.name(a), "a.txt");
        assert_eq!(tree.find_path(&mount), Some(daten));
        assert_eq!(tree.find_path(&mount.join("Projekte")), Some(projekte));
        assert_eq!(tree.find_path(&mount.join("nix")), None);
        // Still found by its UNC path; the other share keeps its own.
        assert_eq!(tree.find_path(Path::new(r"\\NAS\Daten\Projekte")), Some(projekte));
        assert_eq!(tree.path(fotos), Path::new(r"\\NAS\Fotos"));
    }

    /// A share asked for before its computer's shares were found counts it
    /// as read; the computer's folders above stop waiting once it is there.
    #[test]
    fn shares_come_in_while_one_is_read() {
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let mut tree = FsTree::with_on_demand([], [(Path::new(NETWORK), "Network", true)]);
        let network = tree.network().unwrap();
        let nas = tree.add_on_demand(network, &names(&["NAS"]))[0];
        let daten = tree.add_on_demand(nas, &names(&["Daten"]))[0];
        let token = tree.list_on_demand(daten).unwrap();
        // More shares come while "Daten" is read: it moves, its listing follows.
        let shares = tree.add_on_demand(nas, &names(&["Archiv", "Daten"]));
        assert_eq!(shares[1], tree.moved(daten).unwrap());
        tree.apply(Listing { token, entries: vec![file("a", 4)], errors: 0, relist: false });
        assert!(tree.node(shares[1]).is_complete() && tree.is_complete());
        assert_eq!(tree.node(network).size, 4);
        // The virtual root takes no names.
        assert!(tree.add_on_demand(0, &names(&["X"])).is_empty());
    }
}
