//! A compact, immutable file-system index.
//!
//! All nodes live in one `Vec`, all names in one `String`. The children of a
//! directory are stored next to each other, sorted by size (largest first), so
//! a directory's children are simply the range `first_child..first_child + child_count`.
//! That keeps a scan of millions of entries at roughly 50 bytes per entry.

use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

pub type NodeId = u32;

/// Marks "no node" (the parent of the root).
pub const NO_NODE: NodeId = NodeId::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
    /// Symbolic link, junction or other reparse point. Never followed.
    Link,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: NodeId,
    pub first_child: NodeId,
    pub child_count: u32,
    name_offset: u32,
    name_len: u32,
    pub kind: NodeKind,
    /// The directory, or something below it, could not be read completely.
    pub has_errors: bool,
    /// Logical size in bytes; for a directory the sum of everything below it.
    pub size: u64,
    /// Number of files below a directory (0 for files).
    pub files: u64,
    /// Number of directories below a directory (0 for files).
    pub dirs: u64,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.kind == NodeKind::Dir
    }

    pub fn children(&self) -> Range<NodeId> {
        self.first_child..self.first_child + self.child_count
    }
}

#[derive(Debug)]
pub struct FsTree {
    nodes: Vec<Node>,
    names: String,
    /// Entries that could not be read during the scan.
    pub errors: u64,
    /// How long the scan took.
    pub elapsed: Duration,
}

impl FsTree {
    pub(crate) fn with_capacity(nodes: usize, name_bytes: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(nodes),
            names: String::with_capacity(name_bytes),
            errors: 0,
            elapsed: Duration::ZERO,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push(
        &mut self,
        parent: NodeId,
        name: &str,
        kind: NodeKind,
        size: u64,
        files: u64,
        dirs: u64,
        has_errors: bool,
    ) -> NodeId {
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
            has_errors,
            size,
            files,
            dirs,
        });
        id
    }

    pub(crate) fn set_children(&mut self, id: NodeId, first: NodeId, count: u32) {
        let node = &mut self.nodes[id as usize];
        node.first_child = first;
        node.child_count = count;
    }

    /// The scanned directory. Its name is the full path that was scanned.
    pub fn root(&self) -> NodeId {
        0
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn name(&self, id: NodeId) -> &str {
        let node = &self.nodes[id as usize];
        let start = node.name_offset as usize;
        &self.names[start..start + node.name_len as usize]
    }

    /// Full path of a node, rebuilt by walking up to the root.
    pub fn path(&self, id: NodeId) -> PathBuf {
        let mut parts = Vec::new();
        let mut current = id;
        while current != NO_NODE {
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
}
