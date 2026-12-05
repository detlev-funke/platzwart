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
    use platzwart_shell::registry::{associations_changed, delete_tree, delete_value, get};

    /// Win+E opens this shell folder ("Home" / "This PC") in a new window.
    const WIN_E: &str = r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
    const VERB: &str = "platzwart";
    const CLASSES: [&str; 2] = ["Directory", "Drive"];

    fn set(key: &str, value: Option<&str>, data: &str) -> Result<(), String> {
        platzwart_shell::registry::set(key, value, data).map_err(|e| e.to_string())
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
            // Gone already is as good.
            let _ = delete_tree(WIN_E);
            for class in CLASSES {
                let shell = format!(r"Software\Classes\{class}\shell");
                let _ = delete_tree(&format!(r"{shell}\{VERB}"));
                if get(&shell, None).as_deref() == Some(VERB) {
                    let _ = delete_value(&shell, None);
                }
            }
        }
        associations_changed();
        Ok(())
    }
}

#[cfg(windows)]
pub use imp::{is_enabled, set_enabled};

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
