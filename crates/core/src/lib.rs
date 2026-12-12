//! Platzwart core: everything that works on the file system, without any UI.
//!
//! - [`scan`](mod@scan) walks directories in parallel and streams them into an [`FsTree`].
//! - [`tree`] is the compact index the scan fills, live while it runs. It backs the
//!   whole UI.
//! - [`browse`] decides what to scan (all local drives); [`settings`] reads
//!   and writes the settings files in its settings folder.
//! - [`network`] takes UNC paths apart: the network, its computers and shares.
//! - [`search`] finds entries by name or by content; [`content_cache`] keeps
//!   what it read, compressed, for the next search; [`text`] decides what is
//!   text, for the search and the preview alike.
//! - [`byte_map`] tells how a file's bytes are spread, block by block
//!   (entropy, kind of byte), for the hex view's map of the whole file.
//! - [`treemap`] lays the tree out as squarified tiles for the treemap view.
//! - [`photo`] reads what a photo tells about itself (EXIF): when, which
//!   camera, how exposed.
//! - [`format`](mod@format) turns sizes and counts into display strings.
//! - [`rename`] renames many entries at once by a rule, and undoes it.
//! - [`watch`] notices changes made outside the app; [`activity`] keeps
//!   count of them, file by file, for the user to see.

#![warn(missing_docs)]

pub mod browse;
pub mod byte_map;
pub mod activity;
pub mod content_cache;
pub mod format;
pub mod network;
pub mod photo;
pub mod rename;
pub mod scan;
pub mod search;
pub mod settings;
pub mod text;
pub mod tree;
pub mod treemap;
pub mod watch;

pub use scan::{Listing, OnDemandRoot, Progress, ScanError, ScanRoot, Scanner, scan};
pub use tree::{ALL, Change, ChangeMark, Counted, DirState, FsTree, LensId, Node, NodeId, NodeKind, SharedFsTree, TreeView};
