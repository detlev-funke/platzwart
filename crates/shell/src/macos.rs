//! macOS backend: copy and move of its own ([`crate::copy`]), as on Linux –
//! without Finder's dialogs. Everything else has no backend here yet and is
//! [`crate::unsupported`]'s.

use std::io;
use std::path::{Path, PathBuf};

use crate::{FileOp, OpOutcome, OpUi};

// The rest: what is defined here (copy and move) takes precedence over
// what the glob brings.
pub(crate) use crate::unsupported::*;

/// No dialogs on macOS (as on Linux): a name taken gets a free one, as
/// with [`OpUi::Silent`], and nothing is ever replaced.
pub(crate) fn file_operation(op: FileOp, sources: &[PathBuf], dest_dir: &Path, _ui: OpUi, control: &crate::Control) -> io::Result<OpOutcome> {
    crate::copy::file_operation(op, sources, dest_dir, control)
}

pub(crate) fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)], _ui: OpUi, control: &crate::Control) -> io::Result<OpOutcome> {
    crate::copy::file_operation_each(op, pairs, control)
}
