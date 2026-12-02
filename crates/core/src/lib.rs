//! Platzwart core: everything that works on the file system, without any UI.
//!
//! - [`scan`] walks directories in parallel and streams them into an [`FsTree`].
//! - [`tree`] is the compact index the scan fills, live while it runs. It backs the
//!   whole UI.
//! - [`browse`] decides what to scan (all local drives).
//! - [`search`] finds entries by name or by content.
//! - [`format`] turns sizes and counts into display strings.
//! - [`rename`] renames many entries at once by a rule, and undoes it.
//! - [`watch`] notices changes made outside the app.

pub mod browse;
pub mod format;
pub mod rename;
pub mod scan;
pub mod search;
pub mod tree;
pub mod treemap;
pub mod watch;

pub use scan::{Listing, Progress, ScanError, ScanRoot, Scanner, scan};
pub use tree::{DirState, FsTree, Node, NodeId, NodeKind};
