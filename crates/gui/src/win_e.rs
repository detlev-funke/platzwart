//! Win+E to Platzwart where Windows no longer asks the registry for it
//! (Windows 11 from late 2026 starts Explorer directly, past the entry
//! `default_explorer` sets): Explorer is told to leave the key alone
//! (`DisabledHotkeys`, read when Explorer starts), and a small helper takes
//! it as an ordinary hotkey – `platzwart.exe --win-e`, started at sign-in,
//! with no window and no index. It sees no other key (no keyboard hook). On
//! Win+E it hands over to the Platzwart running, which opens a window, or
//! starts one. For the current user only, no admin rights; switched off,
//! everything goes back.

/// What the helper is started with.
pub const ARG: &str = "--win-e";

/// Whether this system can do it.
pub const SUPPORTED: bool = cfg!(windows);

/// The key, as Explorer's `DisabledHotkeys` names it.
#[cfg_attr(not(windows), allow(dead_code))]
const KEY: char = 'E';

/// The command the helper starts with at sign-in.
#[cfg_attr(not(windows), allow(dead_code))]
fn run_command(exe: &str) -> String {
    format!("\"{exe}\" {ARG}")
}

/// Explorer's `DisabledHotkeys` with `key` in it, once.
#[cfg_attr(not(windows), allow(dead_code))]
fn with_key(keys: &str, key: char) -> String {
    if keys.chars().any(|k| k.eq_ignore_ascii_case(&key)) { keys.to_string() } else { format!("{keys}{key}") }
}

/// … and without it; the user's other keys stay.
#[cfg_attr(not(windows), allow(dead_code))]
fn without_key(keys: &str, key: char) -> String {
    keys.chars().filter(|k| !k.eq_ignore_ascii_case(&key)).collect()
}

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_NOREPEAT, MOD_WIN, RegisterHotKey, UnregisterHotKey};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE,
        PeekMessageW, QS_ALLINPUT, WM_HOTKEY, WM_QUIT,
    };

    use crate::default_explorer::{delete_value, get, set};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_VALUE: &str = "Platzwart Win+E";
    const ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
    const DISABLED: &str = "DisabledHotkeys";
    /// The helper's hotkey, of its thread (and the quick look whether the
    /// key is free).
    pub(super) const HOTKEY: i32 = 0x5057;
    /// How often the helper tries again while Explorer still has the key.
    const RETRY: Duration = Duration::from_secs(5);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// The helper's sign of life, per user and session (`Local\`); set, it
    /// ends.
    fn event_name() -> String {
        let user: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect();
        format!(r"Local\Platzwart-WinE-{user}")
    }

    fn exe() -> Result<String, String> {
        std::env::current_exe().map(|p| p.display().to_string()).map_err(|e| e.to_string())
    }

    /// Switched on for this `platzwart.exe`.
    pub fn is_enabled() -> bool {
        let Ok(exe) = exe() else { return false };
        get(RUN, Some(RUN_VALUE)).is_some_and(|command| command == super::run_command(&exe))
    }

    /// Switches it on or off; whether it waits for Explorer to restart (to
    /// let go of the key, or to take it back).
    pub fn set_enabled(on: bool) -> Result<bool, String> {
        let keys = get(ADVANCED, Some(DISABLED)).unwrap_or_default();
        if on {
            let exe = exe()?;
            set(RUN, Some(RUN_VALUE), &super::run_command(&exe))?;
            set(ADVANCED, Some(DISABLED), &super::with_key(&keys, super::KEY))?;
            // One switched off just now is gone first.
            let name = event_name();
            let until = Instant::now() + Duration::from_secs(2);
            while running(&name) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            let explorer_has_it = !running(&name) && !key_free();
            start_helper(&exe)?;
            Ok(explorer_has_it)
        } else {
            stop(&event_name());
            delete_value(RUN, Some(RUN_VALUE));
            let rest = super::without_key(&keys, super::KEY);
            if rest.is_empty() {
                delete_value(ADVANCED, Some(DISABLED));
            } else if rest != keys {
                set(ADVANCED, Some(DISABLED), &rest)?;
            }
            Ok(rest != keys)
        }
    }

    /// Platzwart started: the helper too, if it is switched on but not
    /// running (ended with an update, say).
    pub fn ensure_running() {
        if is_enabled() && !running(&event_name()) && let Ok(exe) = exe() {
            start_helper(&exe).ok();
        }
    }

    fn start_helper(exe: &str) -> Result<(), String> {
        std::process::Command::new(exe).arg(super::ARG).spawn().map(drop).map_err(|e| e.to_string())
    }

    /// Whether Win+E is free: Explorer leaves it alone and no helper has it.
    fn key_free() -> bool {
        // SAFETY: a hotkey of this thread (no window), given back at once.
        unsafe {
            let free = RegisterHotKey(std::ptr::null_mut(), HOTKEY, MOD_WIN | MOD_NOREPEAT, super::KEY as u32) != 0;
            if free {
                UnregisterHotKey(std::ptr::null_mut(), HOTKEY);
            }
            free
        }
    }

    /// `platzwart.exe --win-e`: waits for Win+E until switched off.
    pub fn run_helper() {
        serve(&event_name(), RETRY, register, unregister, open_platzwart);
    }

    fn register() -> bool {
        // SAFETY: a hotkey of this thread (no window); no pointers.
        unsafe { RegisterHotKey(std::ptr::null_mut(), HOTKEY, MOD_WIN | MOD_NOREPEAT, super::KEY as u32) != 0 }
    }

    fn unregister() {
        // SAFETY: the hotkey `register` took.
        unsafe { UnregisterHotKey(std::ptr::null_mut(), HOTKEY) };
    }

    /// Win+E: a window in the Platzwart running, else a new one.
    fn open_platzwart() {
        if crate::single_instance::hand_over(None) {
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        if let Ok(child) = std::process::Command::new(exe).spawn() {
            // Its window may come to the front: this one got the key.
            // SAFETY: no pointers.
            unsafe { AllowSetForegroundWindow(child.id()) };
        }
    }

    /// Whether a helper serves under `name`.
    pub(super) fn running(name: &str) -> bool {
        // SAFETY: a valid, zero-terminated name; the handle is closed again.
        unsafe {
            let event = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(name).as_ptr());
            if event.is_null() {
                return false;
            }
            CloseHandle(event);
            true
        }
    }

    /// Asks the helper serving under `name` to end.
    pub(super) fn stop(name: &str) {
        // SAFETY: a valid, zero-terminated name; the handle is closed again.
        unsafe {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, wide(name).as_ptr());
            if !event.is_null() {
                SetEvent(event);
                CloseHandle(event);
            }
        }
    }

    /// The helper: `pressed` on each hotkey message of this thread until
    /// `stop`; `register` is tried again every `retry` until it takes the
    /// key. Returns at once if another helper serves under `name`.
    pub(super) fn serve(name: &str, retry: Duration, register: impl Fn() -> bool, unregister: impl Fn(), mut pressed: impl FnMut()) {
        // SAFETY: MSG is plain data; the call only creates this thread's
        // message queue, so messages may be posted to it from now on.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
        // SAFETY: a valid, zero-terminated name; default security (this user).
        let event: HANDLE = unsafe { CreateEventW(std::ptr::null(), 1, 0, wide(name).as_ptr()) };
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
                            WM_HOTKEY if msg.wParam == HOTKEY as usize => pressed(),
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

#[cfg(windows)]
pub use imp::{ensure_running, is_enabled, run_helper, set_enabled};

#[cfg(not(windows))]
pub fn is_enabled() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_enabled(_: bool) -> Result<bool, String> {
    Err("only on Windows".into())
}

#[cfg(not(windows))]
pub fn ensure_running() {}

#[cfg(not(windows))]
pub fn run_helper() {}

#[cfg(test)]
mod tests {
    use super::{run_command, with_key, without_key};

    // The registry is the user's real one, and Win+E the system's: only
    // the commands, the key list and the helper's loop are tested.
    #[test]
    fn the_key_list_keeps_the_users_keys() {
        assert_eq!(with_key("", 'E'), "E");
        assert_eq!(with_key("RX", 'E'), "RXE");
        assert_eq!(with_key("RxE", 'E'), "RxE", "once");
        assert_eq!(with_key("e", 'E'), "e");
        assert_eq!(without_key("REX", 'E'), "RX");
        assert_eq!(without_key("e", 'E'), "");
        assert_eq!(run_command(r"C:\Apps\platzwart.exe"), r#""C:\Apps\platzwart.exe" --win-e"#);
    }

    /// The helper waits for the key, tries again until it gets it, opens
    /// Platzwart on its hotkey only, serves once per name and ends when
    /// asked (with stand-ins for the hotkey and for opening: messages are
    /// posted to its thread, the real Win+E stays untouched).
    #[cfg(windows)]
    #[test]
    fn the_helper_serves_until_stopped() {
        use super::imp::{HOTKEY, running, serve, stop};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc::channel;
        use std::time::{Duration, Instant};
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_HOTKEY};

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
