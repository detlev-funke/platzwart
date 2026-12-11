//! Copy / move through the shell (`SHFileOperationW`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Foundation::ERROR_CANCELLED;
use windows_sys::Win32::UI::Shell::{
    FO_COPY, FO_MOVE, FOF_ALLOWUNDO, FOF_MULTIDESTFILES, FOF_NO_UI, FOF_RENAMEONCOLLISION,
    SHFILEOPSTRUCTW, SHFileOperationW,
};

use super::{com, path};
use crate::{FileOp, OpOutcome, OpUi};

/// `DE_OPCANCELLED`: legacy "operation cancelled" code of SHFileOperation.
const DE_OPCANCELLED: i32 = 0x75;

pub(crate) fn file_operation(
    op: FileOp,
    sources: &[PathBuf],
    dest_dir: &Path,
    ui: OpUi,
    // Explorer's dialog has its own pause and stop.
    _control: &crate::Control,
) -> io::Result<OpOutcome> {
    if sources.is_empty() {
        return Ok(OpOutcome::default());
    }
    let from = path::double_nul_list(sources.iter().map(PathBuf::as_path))?;
    let to = path::double_nul_list([dest_dir])?;

    // With a single source file and a missing `pTo`, SHFileOperationW uses
    // `pTo` as the new *file name*. Make sure the destination is a directory
    // so the sources always end up inside it.
    match fs::metadata(dest_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "the destination is not a directory",
            ));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir_all(dest_dir)?,
        Err(err) => return Err(err),
    }
    run(op, &from, &to, 0, ui)
}

pub(crate) fn file_operation_each(op: FileOp, pairs: &[(PathBuf, PathBuf)], ui: OpUi, _control: &crate::Control) -> io::Result<OpOutcome> {
    if pairs.is_empty() {
        return Ok(OpOutcome::default());
    }
    let from = path::double_nul_list(pairs.iter().map(|(source, _)| source.as_path()))?;
    let to = path::double_nul_list(pairs.iter().map(|(_, dest)| dest.as_path()))?;
    // The folders on the way, so the shell does not ask to create them.
    for (_, dest) in pairs {
        if let Some(dir) = dest.parent() {
            fs::create_dir_all(dir)?;
        }
    }
    run(op, &from, &to, FOF_MULTIDESTFILES, ui)
}

/// `SHFileOperationW` for the double-NUL-terminated lists `from` and `to`.
fn run(op: FileOp, from: &[u16], to: &[u16], extra_flags: u32, ui: OpUi) -> io::Result<OpOutcome> {
    let mut flags = FOF_ALLOWUNDO | extra_flags;
    if ui == OpUi::Silent {
        // FOF_NO_UI = no progress, no confirmations, no error UI;
        // collisions get a new name.
        flags |= FOF_NO_UI | FOF_RENAMEONCOLLISION;
    }
    let mut params = SHFILEOPSTRUCTW {
        hwnd: ptr::null_mut(),
        wFunc: match op {
            FileOp::Copy => FO_COPY,
            FileOp::Move => FO_MOVE,
        },
        pFrom: from.as_ptr(),
        pTo: to.as_ptr(),
        fFlags: flags as u16, // all FOF_* flags fit in 16 bits
        fAnyOperationsAborted: 0,
        hNameMappings: ptr::null_mut(),
        lpszProgressTitle: ptr::null(),
    };

    com::ensure_initialized();
    // SAFETY: `from` and `to` are double-NUL-terminated UTF-16 path lists that
    // outlive the call; no owner window, no progress title and no name
    // mapping handle are requested, so all other pointers may be null.
    let code = unsafe { SHFileOperationW(&mut params) };
    let aborted = params.fAnyOperationsAborted != 0;

    if code == 0 {
        Ok(OpOutcome { aborted })
    } else if code == ERROR_CANCELLED as i32
        || code == DE_OPCANCELLED
        || (aborted && ui == OpUi::Explorer)
    {
        // Cancelled by the user (or after an error dialog the user saw).
        Ok(OpOutcome { aborted: true })
    } else {
        Err(shell_error(code))
    }
}

/// Maps an `SHFileOperationW` return code to an `io::Error`. The function
/// returns legacy `DE_*` codes (which take precedence over Win32 codes with
/// the same value) or ordinary Win32 error codes.
fn shell_error(code: i32) -> io::Error {
    use io::ErrorKind as Kind;
    let (kind, message) = match code {
        0x71 => (
            Kind::InvalidInput,
            "source and destination are the same file",
        ),
        0x72 => (
            Kind::InvalidInput,
            "several sources but only one destination file",
        ),
        0x73 => (Kind::InvalidInput, "cannot rename across directories"),
        0x74 => (Kind::InvalidInput, "the source is a root directory"),
        0x76 => (
            Kind::InvalidInput,
            "the destination is inside the source folder",
        ),
        0x78 => (Kind::PermissionDenied, "access to the source was denied"),
        0x79 => (
            Kind::InvalidFilename,
            "the source or destination path is too deep",
        ),
        0x7A => (Kind::InvalidInput, "several destinations for one source"),
        0x7C => (
            Kind::NotFound,
            "a source or destination path is invalid or missing",
        ),
        0x7D => (
            Kind::InvalidInput,
            "source and destination are the same folder",
        ),
        0x7E => (
            Kind::NotADirectory,
            "a file exists where the destination folder should be",
        ),
        0x80 => (
            Kind::IsADirectory,
            "a folder exists where the destination file should be",
        ),
        0x81 => (Kind::InvalidFilename, "a file name is too long"),
        0x82..=0x84 => (
            Kind::ReadOnlyFilesystem,
            "the destination is a read-only optical disc",
        ),
        0x85 => (
            Kind::FileTooLarge,
            "a file is too large for the destination",
        ),
        0x86..=0x88 => (
            Kind::PermissionDenied,
            "the source is a read-only optical disc",
        ),
        0xB7 => (Kind::InvalidFilename, "a path exceeded MAX_PATH"),
        0x402 => (
            Kind::NotFound,
            "unknown error, typically an invalid source or destination path",
        ),
        0x10000 => (Kind::Other, "unspecified error at the destination"),
        0x10074 => (Kind::InvalidInput, "the destination is a root directory"),
        _ => return io::Error::from_raw_os_error(code),
    };
    io::Error::new(kind, format!("{message} (shell error {code:#x})"))
}
