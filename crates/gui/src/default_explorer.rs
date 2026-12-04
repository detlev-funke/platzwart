//! Platzwart instead of Explorer for folders (Windows): Win+E and opening a
//! folder – a double-click on the desktop, "Open folder" in other programs –
//! start Platzwart with that folder. The same entries Directory Opus and
//! others use, only for the current user (HKEY_CURRENT_USER, no admin
//! rights); switching it off removes them again. The taskbar and the desktop
//! stay Explorer's, and "Show in Explorer" keeps opening Explorer, as it
//! starts explorer.exe directly.

/// Whether this system can do it.
pub const SUPPORTED: bool = cfg!(windows);

/// The command a folder is opened with.
fn open_command(exe: &str) -> String {
    format!("\"{exe}\" \"%1\"")
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
    };
    use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};

    /// Win+E opens this shell folder ("Home" / "This PC") in a new window.
    const WIN_E: &str = r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
    const VERB: &str = "platzwart";
    const CLASSES: [&str; 2] = ["Directory", "Drive"];

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(crate) fn set(key: &str, value: Option<&str>, data: &str) -> Result<(), String> {
        let (key, data) = (wide(key), wide(data));
        let name = value.map(wide);
        let name_ptr = name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
        // SAFETY: all pointers are valid, NUL-terminated UTF-16 for the call.
        let status = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name_ptr, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
        };
        if status == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(status as i32).to_string()) }
    }

    pub(crate) fn get(key: &str, value: Option<&str>) -> Option<String> {
        let key = wide(key);
        let name = value.map(wide);
        let name_ptr = name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
        let mut buffer = vec![0u16; 2048];
        let mut size = (buffer.len() * 2) as u32;
        // SAFETY: the buffer holds `size` bytes; the other pointers are valid.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name_ptr,
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        (status == 0).then(|| {
            let len = (size as usize / 2).saturating_sub(1);
            String::from_utf16_lossy(&buffer[..len])
        })
    }

    fn delete_tree(key: &str) {
        let key = wide(key);
        // SAFETY: valid NUL-terminated UTF-16.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
    }

    /// A value of `key` (`None`: its default value).
    pub(crate) fn delete_value(key: &str, value: Option<&str>) {
        let key = wide(key);
        let name = value.map(wide);
        let name_ptr = name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
        // SAFETY: valid NUL-terminated UTF-16; a null value name is the default value.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name_ptr) };
    }

    fn notify() {
        // SAFETY: SHCNE_ASSOCCHANGED takes no items.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
    }

    fn exe() -> Result<String, String> {
        std::env::current_exe().map(|p| p.display().to_string()).map_err(|e| e.to_string())
    }

    pub fn is_enabled() -> bool {
        let Ok(exe) = exe() else { return false };
        let win_e = get(&format!(r"{WIN_E}\shell\opennewwindow\command"), None);
        let folders = get(&format!(r"Software\Classes\Directory\shell\{VERB}\command"), None);
        win_e.is_some_and(|c| c.contains(&exe)) && folders.is_some_and(|c| c.contains(&exe))
    }

    pub fn set_enabled(on: bool, label: &str) -> Result<(), String> {
        if on {
            let exe = exe()?;
            let command = format!(r"{WIN_E}\shell\opennewwindow\command");
            set(&command, None, &format!("\"{exe}\""))?;
            // Without this empty value Windows ignores the command.
            set(&command, Some("DelegateExecute"), "")?;
            for class in CLASSES {
                let shell = format!(r"Software\Classes\{class}\shell");
                set(&format!(r"{shell}\{VERB}"), None, label)?;
                set(&format!(r"{shell}\{VERB}\command"), None, &super::open_command(&exe))?;
                set(&shell, None, VERB)?;
            }
        } else {
            delete_tree(WIN_E);
            for class in CLASSES {
                let shell = format!(r"Software\Classes\{class}\shell");
                delete_tree(&format!(r"{shell}\{VERB}"));
                if get(&shell, None).as_deref() == Some(VERB) {
                    delete_value(&shell, None);
                }
            }
        }
        notify();
        Ok(())
    }
}

#[cfg(windows)]
pub use imp::{is_enabled, set_enabled};
// HKEY_CURRENT_USER, also for `crate::win_e`.
#[cfg(windows)]
pub(crate) use imp::{delete_value, get, set};

#[cfg(not(windows))]
pub fn is_enabled() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_enabled(_: bool, _: &str) -> Result<(), String> {
    Err("only on Windows".into())
}

#[cfg(test)]
mod tests {
    // The registry is the user's real one, so only the command is tested.
    #[test]
    fn command_passes_the_folder() {
        assert_eq!(super::open_command(r"C:\Apps\platzwart.exe"), r#""C:\Apps\platzwart.exe" "%1""#);
    }
}
