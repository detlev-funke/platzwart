//! Platzwart core: everything that works on the file system, without any UI.
//!
//! - [`scan`] walks a directory tree in parallel and builds an [`FsTree`].
//! - [`tree`] is the compact, read-only index the scan produces. It backs the
//!   size view now and will back file-name search later.
//! - [`format`] turns sizes and counts into display strings.

pub mod format;
pub mod scan;
pub mod tree;
pub mod treemap;

pub use scan::{Progress, ScanError, scan};
pub use tree::{FsTree, Node, NodeId, NodeKind};
