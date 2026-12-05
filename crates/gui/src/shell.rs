//! Desktop integration: open, open with, reveal, properties, recycle bin.

use std::io;
use std::path::{Path, PathBuf};

use gpui_kit::App;

/// Whether the platform offers an "Open with" chooser and a properties dialog.
pub const HAS_OPEN_WITH: bool = cfg!(windows);
pub const HAS_PROPERTIES: bool = cfg!(windows);

pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") { tr!("Show in Finder") } else { tr!("Show in Explorer") }
}

/// Open with the program the desktop associates with the file. On Windows,
/// as Explorer does on a double-click: with the file's default verb and
/// in its own folder, so a batch file (`.cmd`, `.bat`) with relative paths
/// finds what lies next to it.
pub fn open(path: &Path, cx: &App) {
    #[cfg(windows)]
    {
        let _ = cx;
        windows::open(path);
    }
    #[cfg(not(windows))]
    cx.open_with_system(path);
}

/// Show the entry selected in Explorer or Finder. On Windows explorer.exe
/// itself is started: the shell's way (`SHOpenFolderAndSelectItems`, which
/// gpui takes) opens the folder with its default verb – Platzwart's own,
/// once Platzwart opens folders instead of Explorer.
pub fn reveal(path: &Path, cx: &App) {
    #[cfg(windows)]
    {
        let _ = cx;
        let command = reveal_command(path);
        #[cfg(not(test))]
        windows::start_explorer(command);
        #[cfg(test)]
        REVEALED.with_borrow_mut(|revealed| revealed.push(command));
    }
    #[cfg(not(windows))]
    cx.reveal_path(path);
}

/// explorer.exe showing `path` selected in its folder.
#[cfg(windows)]
fn reveal_command(path: &Path) -> std::process::Command {
    use std::os::windows::process::CommandExt as _;
    let explorer = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("explorer.exe"), |root| PathBuf::from(root).join("explorer.exe"));
    let mut command = std::process::Command::new(explorer);
    // One piece, the path in quotes: explorer.exe reads its command line
    // itself, a drive's backslash stays single ("C:\").
    command.raw_arg(format!("/select,\"{}\"", path.display()));
    command
}

#[cfg(all(windows, test))]
thread_local! {
    /// What tests showed in Explorer, in turn (nothing is started).
    static REVEALED: std::cell::RefCell<Vec<std::process::Command>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Moves `paths` to the recycle bin (Windows) or the trash (macOS) in one
/// go – one shell operation, quick also for many entries. Whether each
/// went, the caller sees on disk.
pub fn trash_all(paths: &[PathBuf]) -> Result<(), String> {
    trash::delete_all(paths).map_err(|e| e.to_string())
}

/// Deletes `paths` for good, past the recycle bin: files (read-only ones
/// too) and folders with everything in them; links are removed, never
/// followed. Goes on past what fails and tells the first failure.
pub fn erase_all(paths: &[PathBuf]) -> Result<(), String> {
    let mut first = None;
    for path in paths {
        if let Err(err) = erase(path) {
            first.get_or_insert_with(|| format!("{}: {err}", path.display()));
        }
    }
    first.map_or(Ok(()), Err)
}

fn erase(path: &Path) -> io::Result<()> {
    let kind = std::fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        return std::fs::remove_dir_all(path);
    }
    if kind.is_symlink() {
        // A link to a folder is removed as a folder on Windows.
        return std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path));
    }
    match std::fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            // Read-only: allowed to go, as in Explorer.
            let mut permissions = std::fs::metadata(path)?.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            std::fs::set_permissions(path, permissions)?;
            std::fs::remove_file(path)
        }
        other => other,
    }
}

/// Starts `program` with `paths` as its arguments, in the folder of the
/// first; it runs on by itself.
pub fn start_program(program: &Path, paths: &[PathBuf]) -> io::Result<()> {
    program_command(program, paths).spawn().map(drop)
}

fn program_command(program: &Path, paths: &[PathBuf]) -> std::process::Command {
    use std::process::{Command, Stdio};
    // An app on macOS is a folder: `open` starts it with the files.
    let mut command = if cfg!(target_os = "macos") && program.extension().is_some_and(|e| e == "app") {
        let mut open = Command::new("open");
        open.arg("-a").arg(program);
        open
    } else {
        Command::new(program)
    };
    command.args(paths).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(dir) = paths.first().and_then(|p| p.parent()).filter(|d| d.is_dir()) {
        command.current_dir(dir);
    }
    command
}

/// Rename within the same folder; returns the new path.
pub fn rename(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    let new_name = new_name.trim();
    if new_name.is_empty() || new_name.contains(['/', '\\']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, tr!("Invalid name")));
    }
    let target = path.with_file_name(new_name);
    if target.exists() && !same_file_name_ignoring_case(path, &target) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, tr!("Name already exists")));
    }
    std::fs::rename(path, &target)?;
    Ok(target)
}

/// Renaming `a.txt` to `A.txt` is fine on case-insensitive file systems.
fn same_file_name_ignoring_case(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

#[cfg(windows)]
mod windows {
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;

    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows_sys::Win32::UI::Shell::{
        OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO, SHOP_FILEPATH, SHObjectProperties, SHOpenWithDialog,
    };

    fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain([0]).collect()
    }

    /// Whether the process runs with administrator rights.
    pub fn is_elevated() -> bool {
        // SAFETY: no arguments; it only reads the process token.
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
    }

    /// Switches the backup privilege on for this process, if its token has
    /// it (with administrator rights): folders then read whatever their
    /// permissions say – System Volume Information, other users' folders.
    /// Reading only: the restore privilege (writing past them) stays off.
    /// `false` if the token does not have it.
    pub fn enable_backup_reading() -> std::io::Result<bool> {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
        use windows_sys::Win32::Security::{
            AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
            TOKEN_PRIVILEGES, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let name = wide("SeBackupPrivilege");
        let mut token: HANDLE = std::ptr::null_mut();
        let mut luid = LUID { LowPart: 0, HighPart: 0 };
        // SAFETY: plain out-parameters; the token handle is closed below.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let result = if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                let privileges = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
                };
                if AdjustTokenPrivileges(token, 0, &privileges, 0, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    // It "succeeds" without the privilege too, and says so here.
                    Ok(GetLastError() != ERROR_NOT_ALL_ASSIGNED)
                }
            };
            CloseHandle(token);
            result
        }
    }

    /// Waits until the user has answered Windows' question, then until the
    /// new Platzwart has taken the handover – on a thread of its own, never
    /// the window's (see `super::open_elevated`). `owner`: the native handle
    /// of the window asking.
    pub fn open_elevated(path: &Path, handover: &Path, owner: isize) -> std::io::Result<bool> {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Com::COINIT_DISABLE_OLE1DDE;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        use windows_sys::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        const ERROR_CANCELLED: i32 = 1223;
        let exe = std::env::current_exe()?;
        let arguments =
            format!("{} {} {}", super::quoted_argument(path), crate::handover::FLAG, super::quoted_argument(handover));
        let (verb, file, parameters) = (wide("runas"), wide(&exe), wide(arguments));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
            hwnd: owner as _,
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            lpParameters: parameters.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        // SAFETY: COM as ShellExecuteEx asks for it, on this thread only;
        // `info` is filled as documented, its strings are NUL-terminated
        // UTF-16 and outlive the call.
        unsafe {
            let initialized = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) >= 0;
            let started = ShellExecuteExW(&mut info) != 0;
            let err = std::io::Error::last_os_error();
            if initialized {
                CoUninitialize();
            }
            if started {
                let process = info.hProcess;
                let taken = crate::handover::wait_taken(handover, crate::handover::WITHIN, |pause| {
                    if process.is_null() {
                        std::thread::sleep(pause);
                        return false;
                    }
                    WaitForSingleObject(process, pause.as_millis() as u32) == WAIT_OBJECT_0
                });
                if !process.is_null() {
                    CloseHandle(process);
                }
                return Ok(taken);
            }
            if err.raw_os_error() == Some(ERROR_CANCELLED) {
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
            }
            Err(err)
        }
    }

    /// Opens `path` on a thread of its own (the shell may take a while to
    /// answer), in its own folder; what fails, the shell says itself.
    pub fn open(path: &Path) {
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let path = path.to_path_buf();
        let _ = std::thread::Builder::new().name("open".into()).spawn(move || {
            let _ = execute(&path, SW_SHOWNORMAL);
        });
    }

    /// `path` started with its default verb (`open` where it has none), its
    /// folder the working folder; `show` as for `ShowWindow`. The process
    /// started, where the shell tells it (not when a running program takes
    /// the file).
    pub fn execute(path: &Path, show: i32) -> std::io::Result<Option<std::os::windows::io::OwnedHandle>> {
        use std::os::windows::io::FromRawHandle as _;
        use windows_sys::Win32::System::Com::COINIT_DISABLE_OLE1DDE;
        use windows_sys::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
        let file = wide(path);
        let folder = path.parent().filter(|dir| !dir.as_os_str().is_empty()).map(wide);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
            lpFile: file.as_ptr(),
            lpDirectory: folder.as_ref().map_or(std::ptr::null(), |dir| dir.as_ptr()),
            nShow: show,
            ..Default::default()
        };
        // SAFETY: COM as ShellExecuteEx asks for it, on this thread only;
        // `info` is filled as documented, its strings are NUL-terminated
        // UTF-16 and outlive the call; the process handle it gives is ours
        // to close (the `OwnedHandle` does).
        unsafe {
            let initialized = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) >= 0;
            let started = ShellExecuteExW(&mut info) != 0;
            let err = std::io::Error::last_os_error();
            if initialized {
                CoUninitialize();
            }
            if !started {
                return Err(err);
            }
            Ok((!info.hProcess.is_null()).then(|| std::os::windows::io::OwnedHandle::from_raw_handle(info.hProcess)))
        }
    }

    /// The system's "Open with" chooser; it opens the file with the program
    /// picked. (The verb "openas" for ShellExecute does nothing on current
    /// Windows for files that have a program already.) The dialog is modal,
    /// so it runs on a thread of its own and the window stays responsive.
    pub fn open_with(path: &Path) {
        let file = wide(path);
        let _ = std::thread::Builder::new().name("open-with".into()).spawn(move || {
            let info = OPENASINFO {
                pcszFile: file.as_ptr(),
                pcszClass: std::ptr::null(),
                oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC,
            };
            // SAFETY: the dialog needs a single-threaded apartment on this
            // thread; `file` (NUL-terminated UTF-16) outlives the call.
            unsafe {
                let initialized = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0;
                SHOpenWithDialog(std::ptr::null_mut(), &info);
                if initialized {
                    CoUninitialize();
                }
            }
        });
    }

    /// Starts `explorer` (see `reveal_command`). Its window is the shell
    /// process's, which may come to the front: this one was clicked.
    #[cfg(not(test))]
    pub fn start_explorer(mut explorer: std::process::Command) {
        use std::process::Stdio;
        use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        // SAFETY: no pointers.
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let _ = explorer.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }

    pub fn properties(path: &Path) {
        let file = wide(path);
        // SAFETY: NUL-terminated UTF-16 path that outlives the call. The shell
        // shows the dialog on its own thread.
        unsafe {
            SHObjectProperties(std::ptr::null_mut(), SHOP_FILEPATH as u32, file.as_ptr(), std::ptr::null());
        }
    }
}

/// Whether the folder may not be read (access denied, not just missing).
pub fn is_locked(path: &Path) -> bool {
    matches!(std::fs::read_dir(path), Err(err) if err.kind() == io::ErrorKind::PermissionDenied)
}

/// Whether Platzwart can start itself with administrator rights: on
/// Windows, unless it runs with them already.
pub fn can_elevate() -> bool {
    #[cfg(windows)]
    {
        !windows::is_elevated()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether Platzwart runs with administrator rights (Windows only).
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        windows::is_elevated()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// With administrator rights: lets this process read every folder, past
/// its permissions (the backup privilege; reading only). Without them
/// nothing changes. Whether it is on now.
pub fn enable_backup_reading() -> bool {
    #[cfg(windows)]
    {
        windows::is_elevated() && windows::enable_backup_reading().unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Starts Platzwart once more, with administrator rights, showing `path`
/// and taking over what `handover` (a file, see [`crate::handover`])
/// holds; Windows asks first (User Account Control). Whether the new one
/// took it over – then this one may go; `false` if it ended before or took
/// too long. `Interrupted` if the user said no. `owner`: the native handle
/// of the window asking.
///
/// While Windows asks, the thread that asked keeps handling the messages
/// of its windows – on the window's own thread that would run gpui again in
/// the middle of the click that asked, which it does not survive (Platzwart
/// closed, and with it went the start). So the question waits on a thread
/// of its own. (Only once it has come back may this one end: until then
/// the new one waits, held by Windows.)
pub fn open_elevated(path: PathBuf, handover: PathBuf, owner: isize) -> impl Future<Output = io::Result<bool>> {
    on_own_thread("elevate", move || {
        #[cfg(windows)]
        {
            windows::open_elevated(&path, &handover, owner)
        }
        #[cfg(not(windows))]
        {
            let _ = (path, handover, owner);
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    })
}

/// Runs `work` on a thread of its own, now; its result, once there.
fn on_own_thread<T: Send + 'static>(
    name: &'static str,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> impl Future<Output = io::Result<T>> {
    let (done, result) = async_channel::bounded(1);
    let started = std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = done.send_blocking(work());
    });
    async move {
        started?;
        result.recv().await.unwrap_or_else(|_| Err(io::Error::other("the thread ended without a result")))
    }
}

/// `path` as one argument on a Windows command line: quoted, and a final
/// backslash doubled (`"C:\\"`), else it would escape the closing quote.
fn quoted_argument(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text.ends_with('\\') { format!("\"{text}\\\"") } else { format!("\"{text}\"") }
}

/// The "Open with" chooser. Does nothing where unsupported.
pub fn open_with(path: &Path) {
    #[cfg(windows)]
    windows::open_with(path);
    #[cfg(not(windows))]
    let _ = path;
}

/// The file's properties dialog. Does nothing where unsupported.
pub fn properties(path: &Path) {
    #[cfg(windows)]
    windows::properties(path);
    #[cfg(not(windows))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::{is_locked, on_own_thread, program_command, quoted_argument};
    use std::path::{Path, PathBuf};

    /// A batch file opened runs in its own folder, as from Explorer: a
    /// relative path in it finds what lies next to it (started hidden and
    /// waited for; it writes where it ran next to itself).
    #[cfg(windows)]
    #[test]
    fn a_batch_file_runs_in_its_folder() {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let dir = std::env::temp_dir().join(format!("platzwart-open-in-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("where.cmd");
        std::fs::write(&script, "@echo %CD%> \"%~dp0here.txt\"\r\n").unwrap();
        let process = super::windows::execute(&script, SW_HIDE).unwrap().expect("cmd.exe started");
        // SAFETY: a process handle held until the end of the test.
        let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), 30_000) };
        let here = std::fs::read_to_string(dir.join("here.txt"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(waited, WAIT_OBJECT_0, "done in time");
        let here = here.expect("it ran");
        assert_eq!(here.trim().trim_end_matches('\\').to_lowercase(), dir.to_string_lossy().to_lowercase());
    }

    /// The work runs on another thread – started at once, not when the
    /// result is first asked for – and its result, errors too, comes back.
    #[test]
    fn work_on_a_thread_of_its_own() {
        let here = std::thread::current().id();
        let (ran, waits) = std::sync::mpsc::channel();
        let there = on_own_thread("test-work", move || {
            ran.send(()).unwrap();
            Ok(std::thread::current().id())
        });
        waits.recv_timeout(std::time::Duration::from_secs(10)).expect("started before being awaited");
        assert_ne!(block_on(there).unwrap(), here);
        let failed = on_own_thread("test-work", || Err::<(), _>(std::io::Error::from(std::io::ErrorKind::Interrupted)));
        assert_eq!(block_on(failed).unwrap_err().kind(), std::io::ErrorKind::Interrupted);
    }

    /// Waits for `future` on this thread.
    fn block_on<F: Future>(future: F) -> F::Output {
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};
        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut future = std::pin::pin!(future);
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
                return output;
            }
            std::thread::park();
        }
    }

    /// The backup privilege is switched on exactly with administrator
    /// rights (tests run without: the token lacks it, nothing changes).
    #[cfg(windows)]
    #[test]
    fn backup_reading_only_with_administrator_rights() {
        let elevated = super::windows::is_elevated();
        assert_eq!(super::windows::enable_backup_reading().unwrap(), elevated);
        assert_eq!(super::enable_backup_reading(), elevated);
    }

    /// A program added to the menu gets the selection as its arguments and
    /// starts in the folder of the first (nothing is started here).
    #[test]
    fn starting_programs() {
        let dir = std::env::temp_dir();
        let (a, b) = (dir.join("a b.txt"), dir.join("c.txt"));
        let command = program_command(Path::new("werkzeug.exe"), &[a.clone(), b.clone()]);
        assert_eq!(command.get_program(), "werkzeug.exe");
        assert_eq!(command.get_args().collect::<Vec<_>>(), [a.as_os_str(), b.as_os_str()]);
        assert_eq!(command.get_current_dir(), Some(dir.as_path()));
        let nowhere = program_command(Path::new("werkzeug.exe"), &[PathBuf::from("gibt es nicht/x.txt")]);
        assert_eq!(nowhere.get_current_dir(), None);
    }

    /// "Show in Explorer" starts explorer.exe itself with the entry
    /// selected – not the folder's default verb, which may be Platzwart's
    /// (nothing is started here).
    #[cfg(windows)]
    #[gpui_kit::test]
    fn show_in_explorer_starts_explorer(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            super::reveal(Path::new(r"D:\Daten, alt\Bericht 1.txt"), cx);
            super::reveal(Path::new(r"C:\"), cx);
        });
        let started: Vec<(PathBuf, Vec<String>)> = super::REVEALED
            .take()
            .iter()
            .map(|c| (PathBuf::from(c.get_program()), c.get_args().map(|a| a.to_string_lossy().into_owned()).collect()))
            .collect();
        assert_eq!(started.len(), 2, "{started:?}");
        assert!(started.iter().all(|(program, _)| program.ends_with("explorer.exe")), "{started:?}");
        assert_eq!(started[0].1, [r#"/select,"D:\Daten, alt\Bericht 1.txt""#]);
        assert_eq!(started[1].1, [r#"/select,"C:\""#]);
    }

    #[test]
    fn command_line_arguments() {
        assert_eq!(quoted_argument(Path::new("D:/Daten/Mit Leerzeichen")), "\"D:/Daten/Mit Leerzeichen\"");
        // A drive root ends in a backslash: doubled, it does not escape the quote.
        let root = std::path::PathBuf::from(format!("C:{}", std::path::MAIN_SEPARATOR));
        if cfg!(windows) {
            assert_eq!(quoted_argument(&root), format!("\"C:{0}{0}\"", std::path::MAIN_SEPARATOR));
        }
    }

    /// A folder the user may not read is locked; a missing one is not.
    #[cfg(windows)]
    #[test]
    fn locked_folders() {
        use std::os::windows::process::CommandExt as _;
        let dir = std::env::temp_dir().join(format!("platzwart-locked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_locked(&dir));
        assert!(!is_locked(&dir.join("gibt es nicht")));
        let user = std::env::var("USERNAME").unwrap();
        let icacls = |args: &[&str]| {
            std::process::Command::new("icacls")
                .arg(&dir)
                .args(args)
                .creation_flags(0x0800_0000)
                .output()
                .unwrap()
        };
        let deny = format!("{user}:(RX)");
        assert!(icacls(&["/deny", &deny]).status.success());
        let locked = is_locked(&dir);
        assert!(icacls(&["/remove:d", &user]).status.success());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(locked, "reading should have been denied");
    }
}
