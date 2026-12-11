//! Desktop integration: open, open with, reveal, properties, recycle bin.
//!
//! The app's layer: which thread a call runs on, the texts, what tests see.
//! Talking to the system (Win32; on Linux xdg-open and D-Bus) is the shell
//! crate's (`platzwart_shell`).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::App;
use platzwart_shell::Control;

/// Whether the platform offers an "Open with" chooser: Windows always;
/// Linux where the desktop portal answers on D-Bus, else the menu item is
/// left out. Tests never ask the bus.
pub fn has_open_with() -> bool {
    if cfg!(all(test, not(windows))) { false } else { platzwart_shell::has_open_with() }
}

/// Whether the platform has a properties dialog to show: Windows always;
/// Linux where the file manager answers on D-Bus, else the menu item is
/// left out. Tests never ask the bus.
pub fn has_properties() -> bool {
    if cfg!(all(test, not(windows))) { false } else { platzwart_shell::has_properties() }
}

/// Asks the desktop early, on a thread of its own, whether it has a
/// properties dialog and an "Open with" chooser (Linux: D-Bus round trips)
/// and which icon theme it uses (Linux: the theme's index and the known
/// file types are read), so the first menu and the first icons do not wait
/// for it.
pub fn ask_ahead() {
    #[cfg(all(target_os = "linux", not(test)))]
    let _ = std::thread::Builder::new().name("ask-desktop".into()).spawn(|| {
        let _ = platzwart_shell::folder_icon(platzwart_shell::IconSize::Small, false);
        let _ = platzwart_shell::has_properties();
        platzwart_shell::has_open_with()
    });
}

pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        tr!("Show in Finder")
    } else if cfg!(windows) {
        tr!("Show in Explorer")
    } else {
        tr!("Show in File Manager")
    }
}

/// Open with the program the desktop associates with the file. On Windows,
/// as Explorer does on a double-click: with the file's default verb and
/// in its own folder, so a batch file (`.cmd`, `.bat`) with relative paths
/// finds what lies next to it; on Linux with `xdg-open`, also in the
/// file's folder. (Tests start nothing: see `OPENED`.)
pub fn open(path: &Path, cx: &App) {
    #[cfg(test)]
    {
        let _ = cx;
        OPENED.with_borrow_mut(|opened| opened.push(path.to_path_buf()));
    }
    #[cfg(all(any(windows, target_os = "linux"), not(test)))]
    {
        let _ = cx;
        // On a thread of its own: the shell may take a while to answer;
        // what fails, it says itself.
        let path = path.to_path_buf();
        let _ = std::thread::Builder::new().name("open".into()).spawn(move || {
            let _ = platzwart_shell::open(&path, platzwart_shell::Show::Normal);
        });
    }
    #[cfg(all(not(any(windows, target_os = "linux")), not(test)))]
    cx.open_with_system(path);
}

#[cfg(test)]
thread_local! {
    /// What tests opened with its program, in turn (nothing is started).
    pub static OPENED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Show the entry selected in Explorer, Finder or the file manager. On
/// Windows explorer.exe itself is started: the shell's way
/// (`SHOpenFolderAndSelectItems`, which gpui takes) opens the folder with
/// its default verb – Platzwart's own, once Platzwart opens folders
/// instead of Explorer. On Linux the file manager is asked over D-Bus
/// (`org.freedesktop.FileManager1`), on a thread of its own; where none
/// answers, the folder opens.
pub fn reveal(path: &Path, cx: &App) {
    #[cfg(windows)]
    {
        let _ = cx;
        let command = reveal_command(path);
        // Its window may come to the front: this one was clicked.
        #[cfg(not(test))]
        let _ = platzwart_shell::start_in_front(command);
        #[cfg(test)]
        REVEALED.with_borrow_mut(|revealed| revealed.push(command));
    }
    #[cfg(target_os = "linux")]
    {
        let _ = cx;
        #[cfg(not(test))]
        {
            let path = path.to_path_buf();
            let _ = std::thread::Builder::new().name("reveal".into()).spawn(move || {
                let _ = platzwart_shell::reveal(&path);
            });
        }
        #[cfg(test)]
        REVEALED.with_borrow_mut(|revealed| revealed.push(path.to_path_buf()));
    }
    #[cfg(not(any(windows, target_os = "linux")))]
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

#[cfg(all(target_os = "linux", test))]
thread_local! {
    /// What tests showed in the file manager, in turn (the bus is never
    /// asked).
    static REVEALED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Moves `paths` to the recycle bin (Windows) or the trash, paused and
/// stopped through `control`, which tells how far it is. On Windows one
/// shell operation (quick also for many entries) that stops between the
/// items it reports; elsewhere a batch at a time. Stopped, what went is
/// in the bin and the rest stays – no error. Whether each went, the caller
/// sees on disk. On macOS the Finder (where it may, else the system) moves
/// them and tells where each is now – `(where it was, where it is)`, what
/// brings them back there; elsewhere undo finds them by their old path,
/// and nothing is told.
pub fn trash_all(paths: &[PathBuf], control: &Arc<Control>) -> (Result<(), String>, Vec<(PathBuf, PathBuf)>) {
    #[cfg(windows)]
    return (platzwart_shell::recycle(paths, control).map_err(|e| e.to_string()), Vec::new());
    #[cfg(target_os = "macos")]
    {
        let mut placed = Vec::new();
        let result = in_batches(paths, control, |batch| {
            let places = platzwart_shell::trash(batch).map_err(|e| e.to_string())?;
            placed.extend(batch.iter().cloned().zip(places));
            Ok(())
        });
        (result, placed)
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    (in_batches(paths, control, |batch| trash::delete_all(batch).map_err(|e| e.to_string())), Vec::new())
}

/// `delete` on `paths` a batch at a time, a stop before each: one entry
/// first, then twice as many while a batch takes less than a tenth of a
/// second (the system's trash may cost the same for one as for many).
/// Goes on past a batch that fails and tells the first failure.
#[cfg(any(test, not(windows)))]
pub fn in_batches(paths: &[PathBuf], control: &Control, mut delete: impl FnMut(&[PathBuf]) -> Result<(), String>) -> Result<(), String> {
    control.add_total(paths.len() as u64);
    let (mut rest, mut size, mut first) = (paths, 1, None);
    while !rest.is_empty() && !control.stop_here() {
        let (batch, after) = rest.split_at(size.min(rest.len()));
        let started = std::time::Instant::now();
        if let Err(err) = delete(batch) {
            first.get_or_insert(err);
        }
        control.add_done(batch.len() as u64);
        if started.elapsed() < std::time::Duration::from_millis(100) {
            size = (size * 2).min(256);
        }
        rest = after;
    }
    first.map_or(Ok(()), Err)
}

/// Deletes `paths` for good, past the recycle bin: files (read-only ones
/// too) and folders with everything in them; links are removed, never
/// followed. Entry by entry, counted first: `control` pauses and stops it
/// between them and tells how far it is – stopped, what is gone is gone,
/// a folder may be left half empty. Goes on past what fails and tells the
/// first failure.
pub fn erase_all(paths: &[PathBuf], control: &Control) -> Result<(), String> {
    control.add_total(paths.iter().map(|path| entries(path)).sum());
    let mut first = None;
    for path in paths {
        if let Err(err) = erase(path, control) {
            if control.is_cancelled() {
                break;
            }
            first.get_or_insert_with(|| format!("{}: {err}", path.display()));
        }
    }
    first.map_or(Ok(()), Err)
}

/// How many entries `path` is, itself and all in it (links not followed).
fn entries(path: &Path) -> u64 {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => 1 + std::fs::read_dir(path).map_or(0, |list| list.flatten().map(|entry| entries(&entry.path())).sum()),
        Ok(_) => 1,
        Err(_) => 0,
    }
}

fn erase(path: &Path, control: &Control) -> io::Result<()> {
    if control.stop_here() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
    }
    let kind = std::fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        // What is in it first, past what fails; then the folder.
        let mut first = None;
        for entry in std::fs::read_dir(path)? {
            if let Err(err) = entry.and_then(|entry| erase(&entry.path(), control)) {
                if control.is_cancelled() {
                    return Err(err);
                }
                first.get_or_insert(err);
            }
        }
        if let Some(err) = first {
            return Err(err);
        }
        without_read_only(path, |path| std::fs::remove_dir(path))?;
    } else if kind.is_symlink() {
        // A link to a folder is removed as a folder on Windows.
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))?;
    } else {
        without_read_only(path, |path| std::fs::remove_file(path))?;
    }
    control.add_done(1);
    Ok(())
}

/// `remove` – again without the read-only mark if that is in the way:
/// allowed to go, as in Explorer.
fn without_read_only(path: &Path, remove: impl Fn(&Path) -> io::Result<()>) -> io::Result<()> {
    match remove(path) {
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            let mut permissions = std::fs::symlink_metadata(path)?.permissions();
            if !permissions.readonly() {
                return Err(err);
            }
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            std::fs::set_permissions(path, permissions)?;
            remove(path)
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
    if !platzwart_core::rename::valid_name(new_name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, tr!("Invalid name")));
    }
    let target = path.with_file_name(new_name);
    // Never over something there – `a.txt` → `A.txt` too, where a folder
    // tells case apart and `A.txt` is another file.
    match platzwart_shell::rename_no_replace(path, &target) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(io::Error::new(io::ErrorKind::AlreadyExists, tr!("Name already exists"))),
        Err(err) => Err(err),
        Ok(()) => Ok(target),
    }
}

/// Whether the folder may not be read (access denied, not just missing).
pub fn is_locked(path: &Path) -> bool {
    matches!(std::fs::read_dir(path), Err(err) if err.kind() == io::ErrorKind::PermissionDenied)
}

/// Whether Platzwart can start itself with administrator rights: on
/// Windows, unless it runs with them already.
pub fn can_elevate() -> bool {
    cfg!(windows) && !is_elevated()
}

/// Whether Platzwart runs with administrator rights (Windows only).
pub fn is_elevated() -> bool {
    platzwart_shell::is_elevated()
}

/// With administrator rights: lets this process read every folder, past
/// its permissions (the backup privilege; reading only). Without them
/// nothing changes. Whether it is on now.
pub fn enable_backup_reading() -> bool {
    is_elevated() && platzwart_shell::enable_backup_reading().unwrap_or(false)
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
        let exe = std::env::current_exe()?;
        let arguments = format!("{} {} {}", quoted_argument(&path), crate::handover::FLAG, quoted_argument(&handover));
        let process = platzwart_shell::start_elevated(&exe, arguments.as_ref(), owner)?;
        // Until the new one has taken the handover, or has ended without.
        Ok(crate::handover::wait_taken(&handover, crate::handover::WITHIN, |pause| process.wait(pause)))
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

/// The "Open with" chooser, on a thread of its own (it is modal, the
/// window stays responsive). Does nothing where unsupported.
pub fn open_with(path: &Path) {
    if has_open_with() {
        let path = path.to_path_buf();
        let _ = std::thread::Builder::new().name("open-with".into()).spawn(move || {
            let _ = platzwart_shell::open_with_dialog(&path);
        });
    }
}

/// The file's properties dialog. Does nothing where unsupported. On Linux
/// the file manager's, asked over D-Bus on a thread of its own.
pub fn properties(path: &Path) {
    if !has_properties() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let path = path.to_path_buf();
        let _ = std::thread::Builder::new().name("properties".into()).spawn(move || {
            let _ = platzwart_shell::properties(&path);
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = platzwart_shell::properties(path);
}

#[cfg(test)]
mod tests {
    use super::{is_locked, on_own_thread, program_command, quoted_argument};
    use std::path::{Path, PathBuf};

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
        assert_eq!(super::enable_backup_reading(), super::is_elevated());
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

    /// A name with a drive would move the file into that drive's current
    /// folder, one with `:` make a stream of another file: refused, and the
    /// file stays where it was.
    #[test]
    fn a_name_with_a_drive_is_refused() {
        let dir = std::env::temp_dir().join(format!("platzwart-drive-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notiz.txt"), "bleibt").unwrap();
        for name in ["c:notiz.txt", "a:b", ".."] {
            let err = super::rename(&dir.join("notiz.txt"), name).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{name}");
        }
        assert_eq!(std::fs::read_to_string(dir.join("notiz.txt")).unwrap(), "bleibt");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// F2 to another case of the name: fine where the folder does not tell
    /// case apart; refused where it does and that name is another file
    /// (a folder of WSL's, say) – which stays as it was.
    #[cfg(windows)]
    #[test]
    fn another_case_never_replaces_a_file() {
        use std::os::windows::process::CommandExt as _;
        let dir = std::env::temp_dir().join(format!("platzwart-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        assert_eq!(super::rename(&dir.join("a.txt"), "A.txt").unwrap(), dir.join("A.txt"));
        assert!(std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().file_name() == "A.txt"));
        std::fs::remove_file(dir.join("A.txt")).unwrap();

        let enabled = std::process::Command::new("fsutil")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&dir)
            .arg("enable")
            .creation_flags(0x0800_0000)
            .output()
            .is_ok_and(|out| out.status.success());
        if !enabled {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("no folders telling case apart here: skipped");
            return;
        }
        std::fs::write(dir.join("a.txt"), "klein").unwrap();
        std::fs::write(dir.join("A.txt"), "gross").unwrap();
        let err = super::rename(&dir.join("a.txt"), "A.txt").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!((read("a.txt"), read("A.txt")), ("klein".to_string(), "gross".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A folder without read permission is locked; a missing one is not
    /// (root reads everything: nothing to check then).
    #[cfg(unix)]
    #[test]
    fn locked_folders_by_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("platzwart-locked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_locked(&dir));
        assert!(!is_locked(&dir.join("gibt es nicht")));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(&dir).is_ok();
        let locked = is_locked(&dir);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(locked || readable, "reading should have been denied");
    }

    /// "Show in File Manager" asks for the entry itself, on a thread of its
    /// own – in tests only noted down: nothing is started, the bus is never
    /// asked (and so no properties dialog is offered).
    #[cfg(target_os = "linux")]
    #[gpui_kit::test]
    fn show_in_the_file_manager(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            super::reveal(Path::new("/home/jan/Daten, alt/Bericht 1.txt"), cx);
            super::reveal(Path::new("/"), cx);
        });
        assert_eq!(super::REVEALED.take(), [PathBuf::from("/home/jan/Daten, alt/Bericht 1.txt"), PathBuf::from("/")]);
        assert!(!super::has_properties());
        super::properties(Path::new("/home/jan"));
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
        // Running as an administrator (GitHub's runners), the folder may be
        // read all the same: then it rightly is not locked.
        let readable = std::fs::read_dir(&dir).is_ok();
        let locked = is_locked(&dir);
        assert!(icacls(&["/remove:d", &user]).status.success());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(locked || readable, "reading should have been denied");
    }
}
