//! Win+E to Platzwart where Windows no longer asks the registry for it
//! (Windows 11 from late 2026 starts Explorer directly, past the entry
//! `default_explorer` sets): Explorer is told to leave the key alone
//! (`DisabledHotkeys`, read when Explorer starts), and a small helper takes
//! it as an ordinary hotkey (no keyboard hook) and starts platzwart.exe.
//!
//! The helper is a program of its own (crates/win-e, ~200 KB): it runs from
//! sign-in on, and a running exe cannot be replaced – were it platzwart.exe,
//! no update could. platzwart.exe carries it (built by build.rs), unpacks it
//! to `%LOCALAPPDATA%\Platzwart` and starts it, at sign-in too, with its own
//! path; a newer Platzwart unpacks its newer helper there. For the current
//! user only, no admin rights; switched off, everything goes back.

/// What the helper of before (platzwart.exe itself) was started with at
/// sign-in; such a start now sets up the helper of its own and ends.
pub const ARG: &str = "--win-e";

/// Whether this system can do it.
pub const SUPPORTED: bool = cfg!(windows);

/// The key, as Explorer's `DisabledHotkeys` names it.
#[cfg_attr(not(windows), allow(dead_code))]
const KEY: char = 'E';

/// The command the helper starts with at sign-in.
#[cfg_attr(not(windows), allow(dead_code))]
fn run_command(helper: &str, platzwart: &str) -> String {
    format!("\"{helper}\" \"{platzwart}\"")
}

/// The helper and the platzwart.exe of `run_command`'s command – none for
/// another (the helper of before: `"…\platzwart.exe" --win-e`).
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_command(command: &str) -> Option<(&str, &str)> {
    let (helper, platzwart) = command.strip_prefix('"')?.strip_suffix('"')?.split_once("\" \"")?;
    (!platzwart.contains('"')).then_some((helper, platzwart))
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
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_NOREPEAT, MOD_WIN, RegisterHotKey, UnregisterHotKey};

    use platzwart_shell::registry::get;

    /// A value of the user's registry; what fails, as text.
    fn set(key: &str, value: Option<&str>, data: &str) -> Result<(), String> {
        platzwart_shell::registry::set(key, value, data).map_err(|e| e.to_string())
    }

    /// Gone already is as good.
    fn delete_value(key: &str, value: Option<&str>) {
        let _ = platzwart_shell::registry::delete_value(key, value);
    }

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_VALUE: &str = "Platzwart Win+E";
    const ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
    const DISABLED: &str = "DisabledHotkeys";
    /// The helper, built from crates/win-e by build.rs.
    pub(super) const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/platzwart-win-e.exe"));
    const HELPER_FILE: &str = "platzwart-win-e.exe";
    /// One still running when a newer one came, set aside.
    const ASIDE: &str = "platzwart-win-e.old";
    const UNPACKING: &str = "platzwart-win-e.new";
    /// Any hotkey id, for the quick look whether the key is free.
    const PROBE: i32 = 0x5057;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// The helper's sign of life, per user and session (`Local\`); set, it
    /// ends. crates/win-e names it the same.
    fn event_name() -> String {
        let user: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect();
        format!(r"Local\Platzwart-WinE-{user}")
    }

    fn exe() -> Result<PathBuf, String> {
        std::env::current_exe().map_err(|e| e.to_string())
    }

    /// Where the helper lives: this machine's, not roaming with the settings.
    fn helper_dir() -> Result<PathBuf, String> {
        std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("Platzwart")).ok_or_else(|| "LOCALAPPDATA is not set".into())
    }

    fn text(path: &Path) -> String {
        path.display().to_string()
    }

    pub fn is_enabled() -> bool {
        get(RUN, Some(RUN_VALUE)).is_some()
    }

    /// Switches it on – for this platzwart.exe – or off; whether it waits
    /// for Explorer to restart (to let go of the key, or to take it back).
    pub fn set_enabled(on: bool) -> Result<bool, String> {
        let keys = get(ADVANCED, Some(DISABLED)).unwrap_or_default();
        let name = event_name();
        if on {
            let exe = exe()?;
            let helper = unpack(&helper_dir()?, HELPER, || stop(&name)).map_err(|e| e.to_string())?;
            set(RUN, Some(RUN_VALUE), &super::run_command(&text(&helper), &text(&exe)))?;
            set(ADVANCED, Some(DISABLED), &super::with_key(&keys, super::KEY))?;
            // Never started with administrator rights: everything Win+E
            // opened would have them. Then one running stays, and it starts
            // with the next Platzwart without them, or at sign-in.
            let elevated = crate::shell::is_elevated();
            // One serving another platzwart.exe, or switched off just now,
            // is gone first.
            if !elevated {
                stop(&name);
            }
            let explorer_has_it = !running(&name) && !key_free();
            if !elevated {
                start(&helper, &exe)?;
            }
            Ok(explorer_has_it)
        } else {
            stop(&name);
            delete_value(RUN, Some(RUN_VALUE));
            let rest = super::without_key(&keys, super::KEY);
            if rest.is_empty() {
                delete_value(ADVANCED, Some(DISABLED));
            } else if rest != keys {
                set(ADVANCED, Some(DISABLED), &rest)?;
            }
            // The helper too, now that it has let go of its file.
            remove_helper_unless_needed();
            Ok(rest != keys)
        }
    }

    /// The helper, unpacked if it is not there as this Platzwart carries
    /// it – also what opens folders where Platzwart stands in for Explorer
    /// (see `default_explorer`).
    pub fn helper() -> Result<PathBuf, String> {
        unpack(&helper_dir()?, HELPER, || stop(&event_name())).map_err(|e| e.to_string())
    }

    /// Removes the helper's files once neither Win+E nor opening folders
    /// needs them.
    pub fn remove_helper_unless_needed() {
        if is_enabled() || crate::default_explorer::is_enabled() {
            return;
        }
        if let Ok(dir) = helper_dir() {
            for file in [HELPER_FILE, ASIDE, UNPACKING] {
                std::fs::remove_file(dir.join(file)).ok();
            }
            // Only if nothing else is in it.
            std::fs::remove_dir(&dir).ok();
        }
    }

    /// Platzwart started (or the helper of before at sign-in): if switched
    /// on, the helper is the one this Platzwart carries, and it runs.
    pub fn ensure_running() {
        // Never with administrator rights (see `set_enabled`).
        if crate::shell::is_elevated() {
            return;
        }
        let Some(command) = get(RUN, Some(RUN_VALUE)) else { return };
        let (Ok(exe), Ok(dir)) = (exe(), helper_dir()) else { return };
        let name = event_name();
        // A newer one came with an update of Platzwart: the old one makes way.
        let Ok(helper) = unpack(&dir, HELPER, || stop(&name)) else { return };
        // Win+E stays with the platzwart.exe it was switched on for – unless
        // that one is gone, or it is still the helper of before.
        let platzwart = match super::parse_command(&command) {
            Some((was, platzwart)) if was == text(&helper) && Path::new(platzwart).is_file() => PathBuf::from(platzwart),
            _ => {
                if set(RUN, Some(RUN_VALUE), &super::run_command(&text(&helper), &text(&exe))).is_err() {
                    return;
                }
                stop(&name);
                exe
            }
        };
        if !running(&name) {
            start(&helper, &platzwart).ok();
        }
    }

    fn start(helper: &Path, platzwart: &Path) -> Result<(), String> {
        std::process::Command::new(helper).arg(platzwart).spawn().map(drop).map_err(|e| e.to_string())
    }

    /// Puts the helper (`bytes`) into `dir`, unless it is there as it is.
    /// One running from an older file is asked to end first (`stop`): a
    /// running exe can be renamed, not overwritten – still running, it is
    /// set aside and removed next time.
    pub(super) fn unpack(dir: &Path, bytes: &[u8], stop: impl FnOnce()) -> io::Result<PathBuf> {
        let path = dir.join(HELPER_FILE);
        let aside = dir.join(ASIDE);
        if std::fs::read(&path).is_ok_and(|have| have == bytes) {
            std::fs::remove_file(&aside).ok();
            return Ok(path);
        }
        std::fs::create_dir_all(dir)?;
        let new = dir.join(UNPACKING);
        std::fs::write(&new, bytes)?;
        if path.exists() {
            stop();
            if std::fs::rename(&new, &path).is_err() {
                std::fs::remove_file(&aside).ok();
                std::fs::rename(&path, &aside)?;
                std::fs::rename(&new, &path)?;
            }
        } else {
            std::fs::rename(&new, &path)?;
        }
        std::fs::remove_file(&aside).ok();
        Ok(path)
    }

    /// Whether Win+E is free: Explorer leaves it alone and no helper has it.
    fn key_free() -> bool {
        // SAFETY: a hotkey of this thread (no window), given back at once.
        unsafe {
            let free = RegisterHotKey(std::ptr::null_mut(), PROBE, MOD_WIN | MOD_NOREPEAT, super::KEY as u32) != 0;
            if free {
                UnregisterHotKey(std::ptr::null_mut(), PROBE);
            }
            free
        }
    }

    /// Whether a helper serves under `name`.
    fn running(name: &str) -> bool {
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

    /// Asks the helper serving under `name` to end, and waits a moment
    /// for it.
    fn stop(name: &str) {
        // SAFETY: a valid, zero-terminated name; the handle is closed again.
        unsafe {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, wide(name).as_ptr());
            if event.is_null() {
                return;
            }
            SetEvent(event);
            CloseHandle(event);
        }
        let until = Instant::now() + Duration::from_secs(2);
        while running(name) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(windows)]
pub use imp::{ensure_running, helper, is_enabled, remove_helper_unless_needed, set_enabled};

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

#[cfg(test)]
mod tests {
    use super::{parse_command, run_command, with_key, without_key};

    // The registry is the user's real one, and Win+E the system's: only
    // the commands, the key list and the unpacking are tested here (the
    // helper itself in crates/win-e).
    #[test]
    fn the_key_list_keeps_the_users_keys() {
        assert_eq!(with_key("", 'E'), "E");
        assert_eq!(with_key("RX", 'E'), "RXE");
        assert_eq!(with_key("RxE", 'E'), "RxE", "once");
        assert_eq!(with_key("e", 'E'), "e");
        assert_eq!(without_key("REX", 'E'), "RX");
        assert_eq!(without_key("e", 'E'), "");
    }

    #[test]
    fn the_command_names_helper_and_platzwart() {
        let (helper, platzwart) = (r"C:\Users\A B\AppData\Local\Platzwart\platzwart-win-e.exe", r"D:\Tools\platzwart.exe");
        let command = run_command(helper, platzwart);
        assert_eq!(command, format!("\"{helper}\" \"{platzwart}\""));
        assert_eq!(parse_command(&command), Some((helper, platzwart)));
        // The helper of before: set up anew.
        assert_eq!(parse_command(r#""D:\Tools\platzwart.exe" --win-e"#), None);
        assert_eq!(parse_command(""), None);
    }

    /// platzwart.exe carries a whole program.
    #[cfg(windows)]
    #[test]
    fn the_helper_is_carried_along() {
        let helper = super::imp::HELPER;
        assert!(helper.starts_with(b"MZ"), "an exe");
        assert!((20_000..1_000_000).contains(&helper.len()), "{} bytes", helper.len());
    }

    /// Unpacked once, kept while the same, replaced when newer – a running
    /// one is asked to end, and set aside while it still runs (its file
    /// mapped as a program here, so Windows holds it like a running one; in
    /// a folder of its own under %TEMP%).
    #[cfg(windows)]
    #[test]
    fn a_newer_helper_replaces_the_running_one() {
        use super::imp::{HELPER, unpack};
        use std::cell::Cell;
        use windows_sys::Win32::Foundation::FreeLibrary;
        use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW};

        let dir = std::env::temp_dir().join(format!("platzwart-test-win-e-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let nothing_to_stop = || panic!("nothing to stop");
        let path = unpack(&dir, HELPER, nothing_to_stop).unwrap();
        assert_eq!(path, dir.join("platzwart-win-e.exe"));
        assert_eq!(std::fs::read(&path).unwrap(), HELPER);
        assert_eq!(unpack(&dir, HELPER, nothing_to_stop).unwrap(), path, "the same one stays");

        let wide: Vec<u16> = path.display().to_string().encode_utf16().chain(Some(0)).collect();
        // SAFETY: a valid, zero-terminated path; mapped only, nothing runs.
        let running = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_IMAGE_RESOURCE) };
        assert!(!running.is_null());
        assert!(std::fs::write(&path, b"x").is_err(), "held like a running exe");

        let stopped = Cell::new(0);
        let newer = b"MZ a newer helper";
        assert_eq!(unpack(&dir, newer, || stopped.set(stopped.get() + 1)).unwrap(), path);
        assert_eq!(std::fs::read(&path).unwrap(), newer);
        assert_eq!(stopped.get(), 1, "the running one asked to end");
        assert!(dir.join("platzwart-win-e.old").exists(), "set aside while it still runs");

        // SAFETY: the module mapped above.
        unsafe { FreeLibrary(running) };
        assert_eq!(unpack(&dir, newer, nothing_to_stop).unwrap(), path);
        assert!(!dir.join("platzwart-win-e.old").exists(), "removed once it ended");
        assert!(!dir.join("platzwart-win-e.new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
