//! Platzwart's Win+E helper, `platzwart-win-e.exe`.
//!
//! Where Windows no longer asks the registry for Win+E, Explorer is told to
//! leave the key alone (`DisabledHotkeys`) and this helper takes it as an
//! ordinary hotkey – no window, no keyboard hook, it sees no other key. On
//! Win+E it starts the `platzwart.exe` it was given, which hands over to the
//! Platzwart running (a window there) or opens one; is that gone (moved,
//! deleted), Explorer opens, as Win+E did before.
//!
//! It is its own small program so that it never holds `platzwart.exe`: a
//! running exe cannot be replaced on Windows, and this one runs from sign-in
//! on. platzwart.exe carries it (built by crates/gui/build.rs), unpacks it to
//! `%LOCALAPPDATA%\Platzwart` and starts it, at sign-in too, as
//! `platzwart-win-e.exe "…\platzwart.exe"`. It knows nothing of Platzwart
//! beyond that path, so an update of Platzwart needs none of it.
//!
//! One per user and session; a named event (`Local\Platzwart-WinE-<user>`)
//! is both its sign of life and how Platzwart ends it.
//!
//! Where Platzwart stands in for Explorer, folders and drives open through
//! it as well (`--open`, then it ends): the registry names this file, which
//! stays where it is, not `platzwart.exe`, which an update may move or
//! delete – then folders open in Explorer instead of not at all.

#![cfg_attr(not(test), windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    helper::run();
}

#[cfg(windows)]
mod helper {
    use std::ffi::{OsStr, OsString, c_void};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    type Handle = *mut c_void;

    /// MSG; Windows fills in what is not read here.
    #[repr(C)]
    #[allow(dead_code)]
    struct Msg {
        hwnd: Handle,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: [i32; 2],
    }

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;
    const INFINITE: u32 = u32::MAX;
    const QS_ALLINPUT: u32 = 0x04FF;
    const MWMO_INPUTAVAILABLE: u32 = 0x0004;
    const PM_NOREMOVE: u32 = 0;
    const PM_REMOVE: u32 = 1;
    pub(crate) const WM_HOTKEY: u32 = 0x0312;
    const WM_QUIT: u32 = 0x0012;
    const MOD_WIN: u32 = 0x0008;
    const MOD_NOREPEAT: u32 = 0x4000;
    #[cfg(test)]
    pub(crate) const EVENT_MODIFY_STATE: u32 = 0x0002;
    #[cfg(test)]
    pub(crate) const SYNCHRONIZE: u32 = 0x0010_0000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub(crate) fn CreateEventW(attributes: *const c_void, manual_reset: i32, initial: i32, name: *const u16) -> Handle;
        #[cfg(test)]
        pub(crate) fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> Handle;
        #[cfg(test)]
        pub(crate) fn SetEvent(event: Handle) -> i32;
        pub(crate) fn CloseHandle(handle: Handle) -> i32;
        pub(crate) fn GetLastError() -> u32;
        #[cfg(test)]
        pub(crate) fn GetCurrentThreadId() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterHotKey(window: Handle, id: i32, modifiers: u32, key: u32) -> i32;
        fn UnregisterHotKey(window: Handle, id: i32) -> i32;
        fn PeekMessageW(msg: *mut Msg, window: Handle, first: u32, last: u32, remove: u32) -> i32;
        fn MsgWaitForMultipleObjectsEx(count: u32, handles: *const Handle, millis: u32, wake: u32, flags: u32) -> u32;
        fn AllowSetForegroundWindow(process: u32) -> i32;
        #[cfg(test)]
        pub(crate) fn PostThreadMessageW(thread: u32, message: u32, wparam: usize, lparam: isize) -> i32;
    }

    /// The hotkey, of this thread.
    pub(crate) const HOTKEY: i32 = 0x5057;
    /// How often it tries again while Explorer still has the key.
    const RETRY: Duration = Duration::from_secs(5);

    pub(crate) fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// Per user and session (`Local\`). Platzwart's `win_e` uses the same.
    fn event_name() -> String {
        let user: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect();
        format!(r"Local\Platzwart-WinE-{user}")
    }

    /// Started to open a folder where Platzwart stands in for Explorer
    /// (crates/gui/src/default_explorer.rs writes it so):
    /// `platzwart-win-e.exe --open "…\platzwart.exe" ["<folder>"]`. It ends
    /// right after starting what opens the folder.
    pub(crate) const OPEN: &str = "--open";

    pub(crate) fn run() {
        let mut args = std::env::args_os().skip(1);
        let first = args.next();
        if first.as_deref() == Some(OsStr::new(OPEN)) {
            let platzwart = args.next().map(PathBuf::from);
            let folder = args.next().map(drive_root);
            open(&target(platzwart.as_deref()), folder.as_deref());
            return;
        }
        let platzwart = first.map(PathBuf::from);
        serve(&event_name(), RETRY, register, unregister, || open(&target(platzwart.as_deref()), None));
    }

    /// A drive passed in quotes arrives as `C:"`: its backslash escaped the
    /// closing quote. That is `C:\`.
    pub(crate) fn drive_root(arg: OsString) -> OsString {
        match arg.to_str().and_then(|text| text.strip_suffix('"')) {
            Some(drive) if drive.len() == 2 && drive.ends_with(':') => format!("{drive}\\").into(),
            _ => arg,
        }
    }

    fn register() -> bool {
        // SAFETY: a hotkey of this thread (no window); no pointers.
        unsafe { RegisterHotKey(std::ptr::null_mut(), HOTKEY, MOD_WIN | MOD_NOREPEAT, u32::from(b'E')) != 0 }
    }

    fn unregister() {
        // SAFETY: the hotkey `register` took.
        unsafe { UnregisterHotKey(std::ptr::null_mut(), HOTKEY) };
    }

    /// What Win+E starts: Platzwart, or Explorer once that is gone.
    pub(crate) fn target(platzwart: Option<&Path>) -> PathBuf {
        match platzwart {
            Some(exe) if exe.is_file() => exe.to_path_buf(),
            _ => std::env::var_os("SystemRoot").map_or_else(|| "explorer.exe".into(), |root| PathBuf::from(root).join("explorer.exe")),
        }
    }

    fn open(exe: &Path, folder: Option<&OsStr>) {
        if let Ok(child) = Command::new(exe).args(folder).spawn() {
            // Its window may come to the front: this one got the key (and
            // Platzwart passes that on to the one running).
            // SAFETY: no pointers.
            unsafe { AllowSetForegroundWindow(child.id()) };
        }
    }

    /// `pressed` on each hotkey message of this thread until the event
    /// `name` is set; `register` is tried again every `retry` until it takes
    /// the key. Returns at once if another helper serves under `name`.
    pub(crate) fn serve(name: &str, retry: Duration, register: impl Fn() -> bool, unregister: impl Fn(), mut pressed: impl FnMut()) {
        // SAFETY: MSG is plain data; the call only creates this thread's
        // message queue, so messages may be posted to it from now on.
        let mut msg: Msg = unsafe { std::mem::zeroed() };
        unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
        // SAFETY: a valid, zero-terminated name; default security (this user).
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, wide(name).as_ptr()) };
        if event.is_null() {
            return;
        }
        // SAFETY: right after the call that set it.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: the handle just opened.
            unsafe { CloseHandle(event) };
            return;
        }
        let mut registered = register();
        let mut next_try = Instant::now() + retry;
        'serving: loop {
            let timeout =
                if registered { INFINITE } else { next_try.saturating_duration_since(Instant::now()).as_millis() as u32 };
            // SAFETY: one valid handle; waits for it or a message.
            let woke = unsafe { MsgWaitForMultipleObjectsEx(1, &event, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
            match woke {
                WAIT_OBJECT_0 => break,
                w if w == WAIT_OBJECT_0 + 1 => {
                    // SAFETY: `msg` is valid for writing.
                    while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                        match msg.message {
                            WM_QUIT => break 'serving,
                            WM_HOTKEY if msg.wparam == HOTKEY as usize => pressed(),
                            _ => {}
                        }
                    }
                }
                WAIT_TIMEOUT => {}
                // Failed: never in a tight loop.
                _ => break,
            }
            if !registered && Instant::now() >= next_try {
                registered = register();
                next_try = Instant::now() + retry;
            }
        }
        if registered {
            unregister();
        }
        // SAFETY: the handle opened above.
        unsafe { CloseHandle(event) };
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::helper::*;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    fn running(name: &str) -> bool {
        // SAFETY: a valid, zero-terminated name; the handle is closed again.
        unsafe {
            let event = OpenEventW(SYNCHRONIZE, 0, wide(name).as_ptr());
            !event.is_null() && CloseHandle(event) != 0
        }
    }

    fn stop(name: &str) {
        // SAFETY: a valid, zero-terminated name; the handle is closed again.
        unsafe {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, wide(name).as_ptr());
            assert!(!event.is_null());
            SetEvent(event);
            CloseHandle(event);
        }
    }

    /// Win+E starts the Platzwart it was given – Explorer once that is gone.
    #[test]
    fn win_e_opens_platzwart_or_explorer() {
        let me = std::env::current_exe().unwrap();
        assert_eq!(target(Some(&me)), me);
        for gone in [Some(Path::new(r"C:\nowhere\platzwart.exe")), None] {
            let explorer = target(gone);
            assert!(explorer.ends_with("explorer.exe"), "{explorer:?}");
            assert!(explorer.is_file(), "{explorer:?}");
        }
    }

    /// A drive in quotes comes with its closing quote escaped; folders as
    /// they are.
    #[test]
    fn a_drive_comes_as_its_root() {
        let root = |arg: &str| drive_root(arg.into()).into_string().unwrap();
        assert_eq!(root("C:\""), r"C:\");
        assert_eq!(root(r"C:\"), r"C:\");
        assert_eq!(root(r"C:\Users\A B"), r"C:\Users\A B");
        assert_eq!(root(r#"C:\a""#), r#"C:\a""#, "only a drive");
        assert_eq!(root(r"\\server\share"), r"\\server\share");
    }

    /// The helper waits for the key, tries again until it gets it, acts on
    /// its hotkey only, serves once per name and ends when asked (with
    /// stand-ins for the hotkey and for opening: messages are posted to its
    /// thread, the real Win+E stays untouched).
    #[test]
    fn the_helper_serves_until_stopped() {
        let name = format!(r"Local\Platzwart-WinE-test-{}", std::process::id());
        let tries = Arc::new(AtomicUsize::new(0));
        let given_back = Arc::new(AtomicBool::new(false));
        let (thread_tx, thread_rx) = channel();
        let (pressed_tx, pressed_rx) = channel();
        let helper = std::thread::spawn({
            let (name, tries, given_back) = (name.clone(), tries.clone(), given_back.clone());
            move || {
                // SAFETY: no arguments.
                thread_tx.send(unsafe { GetCurrentThreadId() }).unwrap();
                serve(
                    &name,
                    Duration::from_millis(20),
                    // Explorer has the key for the first two tries.
                    || tries.fetch_add(1, Ordering::SeqCst) >= 2,
                    || given_back.store(true, Ordering::SeqCst),
                    || pressed_tx.send(()).unwrap(),
                );
            }
        });
        let thread = thread_rx.recv().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !running(&name) {
            assert!(Instant::now() < until, "the helper serves");
            std::thread::sleep(Duration::from_millis(5));
        }

        // A second helper ends at once, without taking the key.
        serve(&name, Duration::from_millis(20), || panic!("only one takes the key"), || {}, || {});

        let post = |id: i32| {
            // SAFETY: no pointers.
            assert_ne!(unsafe { PostThreadMessageW(thread, WM_HOTKEY, id as usize, 0) }, 0);
        };
        post(HOTKEY);
        pressed_rx.recv_timeout(Duration::from_secs(5)).expect("Win+E opens Platzwart");
        post(HOTKEY + 1);
        assert!(pressed_rx.recv_timeout(Duration::from_millis(100)).is_err(), "another hotkey does nothing");

        while tries.load(Ordering::SeqCst) < 3 {
            assert!(Instant::now() < until, "tried again until it got the key");
            std::thread::sleep(Duration::from_millis(5));
        }
        stop(&name);
        helper.join().unwrap();
        assert!(given_back.load(Ordering::SeqCst), "the key given back");
        assert!(!running(&name));
        assert_eq!(tries.load(Ordering::SeqCst), 3, "no tries once it had the key");
    }
}
