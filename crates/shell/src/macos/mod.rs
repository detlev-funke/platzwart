//! macOS backend: copy and move of its own ([`crate::copy`]), as on Linux –
//! without Finder's dialogs; the Finder's "Get Info" window as the
//! properties ([`crate::finder`]). What has no backend here yet is
//! [`crate::unsupported`]'s.

use std::io;
use std::path::{Path, PathBuf};

use crate::{FileOp, OpOutcome, OpUi};

// The rest: what is defined here takes precedence over what the glob
// brings.
pub(crate) use crate::unsupported::*;

/// No dialogs on macOS (as on Linux): a name taken gets a free one, as
/// with [`OpUi::Silent`], and nothing is ever replaced.
pub(crate) fn file_operation(op: FileOp, sources: &[PathBuf], dest_dir: &Path, _ui: OpUi) -> io::Result<OpOutcome> {
    crate::copy::file_operation(op, sources, dest_dir)
}

pub(crate) fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)], _ui: OpUi) -> io::Result<OpOutcome> {
    crate::copy::file_operation_each(op, pairs)
}

/// The Finder's "Get Info" window, asked for on a thread of its own (the
/// Finder may take a moment); returns at once.
pub(crate) fn properties(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    std::thread::Builder::new().name("get-info".into()).spawn(move || crate::finder::get_info(&path)).map(drop)
}

/// The Finder is always there.
pub(crate) fn has_properties() -> bool {
    true
}
