//! Starting things as Explorer does: a file with its default verb, the
//! "Open with" chooser, the properties dialog, the app itself once more with
//! administrator rights; and what the process itself may do with those
//! rights (the backup privilege for reading).

use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::Path;
use std::time::Duration;

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::WaitForSingleObject;
use windows_sys::Win32::UI::Shell::{
    OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    SHOP_FILEPATH, SHObjectProperties, SHOpenWithDialog, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

use super::com;
use super::path::{invalid_input, wide_nul};
use crate::Show;

/// The process of a program started.
pub(crate) type Handle = OwnedHandle;

/// Waits up to `pause` for `process` to end; `true` if it has. Without a
/// process (the shell gave none) it only waits.
pub(crate) fn wait(process: Option<&Handle>, pause: Duration) -> bool {
    let Some(process) = process else {
        std::thread::sleep(pause);
        return false;
    };
    let millis = u32::try_from(pause.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: a process handle we own, open for the call.
    unsafe { WaitForSingleObject(process.as_raw_handle(), millis) == WAIT_OBJECT_0 }
}

fn wide(s: impl AsRef<OsStr>) -> io::Result<Vec<u16>> {
    wide_nul(s.as_ref()).ok_or_else(|| invalid_input("contains a NUL character"))
}

/// `ShellExecuteEx` as both kinds of start need it: `verb` (`None`: the
/// file's default one) on `file` with `parameters`, in `folder`, the dialogs
/// it shows owned by `owner`. The process started, where the shell tells
/// it. COM is entered on this thread first, as the shell asks.
fn shell_execute(
    verb: Option<&str>,
    file: &OsStr,
    parameters: Option<&OsStr>,
    folder: Option<&Path>,
    owner: isize,
    show: i32,
) -> io::Result<Option<Handle>> {
    com::ensure_initialized();
    let verb = verb.map(wide).transpose()?;
    let file = wide(file)?;
    let parameters = parameters.map(wide).transpose()?;
    let folder = folder.map(wide).transpose()?;
    let pointer = |s: &Option<Vec<u16>>| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        hwnd: owner as _,
        lpVerb: pointer(&verb),
        lpFile: file.as_ptr(),
        lpParameters: pointer(&parameters),
        lpDirectory: pointer(&folder),
        nShow: show,
        ..Default::default()
    };
    // SAFETY: `info` is filled as documented; its strings are NUL-terminated
    // UTF-16 and outlive the call. The process handle it gives is ours to
    // close (the `OwnedHandle` does).
    unsafe {
        if ShellExecuteExW(&mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((!info.hProcess.is_null()).then(|| OwnedHandle::from_raw_handle(info.hProcess)))
    }
}

pub(crate) fn open(path: &Path, show: Show) -> io::Result<Option<Handle>> {
    let show = match show {
        Show::Normal => SW_SHOWNORMAL,
        Show::Hidden => SW_HIDE,
    };
    let folder = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    shell_execute(None, path.as_os_str(), None, folder, 0, show)
}

pub(crate) fn start_elevated(program: &Path, arguments: &OsStr, owner: isize) -> io::Result<Option<Handle>> {
    const ERROR_CANCELLED: i32 = 1223;
    shell_execute(Some("runas"), program.as_os_str(), Some(arguments), None, owner, SW_SHOWNORMAL).map_err(|err| {
        if err.raw_os_error() == Some(ERROR_CANCELLED) { io::Error::from(io::ErrorKind::Interrupted) } else { err }
    })
}

pub(crate) fn open_with_dialog(path: &Path) -> io::Result<()> {
    let file = wide(path)?;
    let info = OPENASINFO { pcszFile: file.as_ptr(), pcszClass: std::ptr::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC };
    com::ensure_initialized();
    // SAFETY: COM is entered on this thread; `file` (NUL-terminated UTF-16)
    // outlives the call.
    let hr = unsafe { SHOpenWithDialog(std::ptr::null_mut(), &info) };
    // Cancelled is an answer, not a failure.
    if hr >= 0 || hr == 0x8007_04C7_u32 as i32 { Ok(()) } else { Err(io::Error::from_raw_os_error(hr)) }
}

pub(crate) fn properties(path: &Path) -> io::Result<()> {
    let file = wide(path)?;
    // SAFETY: NUL-terminated UTF-16 path that outlives the call. The shell
    // shows the dialog on its own thread.
    let shown = unsafe { SHObjectProperties(std::ptr::null_mut(), SHOP_FILEPATH as u32, file.as_ptr(), std::ptr::null()) };
    if shown != 0 { Ok(()) } else { Err(io::Error::other("no properties dialog")) }
}

pub(crate) fn start_in_front(mut command: std::process::Command) -> io::Result<()> {
    use std::process::Stdio;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: no pointers.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(drop)
}

pub(crate) fn is_elevated() -> bool {
    // SAFETY: no arguments; it only reads the process token.
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

pub(crate) fn enable_backup_reading() -> io::Result<bool> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let name = wide("SeBackupPrivilege")?;
    let mut token: HANDLE = std::ptr::null_mut();
    let mut luid = LUID { LowPart: 0, HighPart: 0 };
    // SAFETY: plain out-parameters; the token handle is closed below.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) == 0 {
            Err(io::Error::last_os_error())
        } else {
            let privileges =
                TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }] };
            if AdjustTokenPrivileges(token, 0, &privileges, 0, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
                Err(io::Error::last_os_error())
            } else {
                // It "succeeds" without the privilege too, and says so here.
                Ok(GetLastError() != ERROR_NOT_ALL_ASSIGNED)
            }
        };
        CloseHandle(token);
        result
    }
}

#[cfg(test)]
mod tests {
    use crate::{Show, enable_backup_reading, is_elevated, open};
    use std::time::Duration;

    /// A batch file opened runs in its own folder, as from Explorer: a
    /// relative path in it finds what lies next to it (started hidden and
    /// waited for; it writes where it ran next to itself).
    #[test]
    fn a_batch_file_runs_in_its_folder() {
        let dir = std::env::temp_dir().join(format!("platzwart-open-in-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("where.cmd");
        std::fs::write(&script, "@echo %CD%> \"%~dp0here.txt\"\r\n").unwrap();
        let process = open(&script, Show::Hidden).unwrap();
        assert!(process.started(), "cmd.exe started");
        let ended = process.wait(Duration::from_secs(30));
        let here = std::fs::read_to_string(dir.join("here.txt"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ended, "done in time");
        let here = here.expect("it ran");
        assert_eq!(here.trim().trim_end_matches('\\').to_lowercase(), dir.to_string_lossy().to_lowercase());
    }

    /// The backup privilege is switched on exactly with administrator
    /// rights (tests run without: the token lacks it, nothing changes).
    #[test]
    fn backup_reading_only_with_administrator_rights() {
        assert_eq!(enable_backup_reading().unwrap(), is_elevated());
    }
}
