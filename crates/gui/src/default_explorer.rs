//! Platzwart instead of Explorer for folders (Windows): Win+E and opening a
//! folder – a double-click on the desktop, "Open folder" in other programs –
//! start Platzwart with that folder. The same entries Directory Opus and
//! others use, only for the current user (HKEY_CURRENT_USER, no admin
//! rights). The taskbar and the desktop stay Explorer's, and "Show in
//! Explorer" keeps opening Explorer, as it starts explorer.exe directly.
//!
//! The entries name the Win+E helper (`win_e`, unpacked to
//! `%LOCALAPPDATA%\Platzwart`), not `platzwart.exe`: the helper stays where it
//! is, while an update may move or delete the folder `platzwart.exe` came in.
//! It starts that `platzwart.exe` with the folder – or Explorer, once it is
//! gone –, so folders never stop opening. Each start of Platzwart puts the
//! entries right again (`repair`): to itself, should the one they name be
//! gone.
//!
//! What another file manager had set there is kept aside when switched on
//! and put back when switched off.

// The logic is tested on every platform; only Windows switches it.
#![cfg_attr(not(windows), allow(dead_code))]

use std::ffi::OsString;
use std::path::PathBuf;

/// Whether this system can do it.
pub const SUPPORTED: bool = cfg!(windows);

/// How the helper is told to open a folder (crates/win-e names it the same).
const OPEN_ARG: &str = "--open";

/// Win+E opens this shell folder ("Home" / "This PC") in a new window.
const WIN_E: &str = r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
const WIN_E_COMMAND: &str = r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command";
const DELEGATE: &str = "DelegateExecute";
const VERB: &str = "platzwart";
const CLASSES: [&str; 2] = ["Directory", "Drive"];
/// What was there before (see `keep_aside`).
const ASIDE: &str = r"Software\Platzwart\Explorer";
/// Set once what was there is kept aside.
const KEPT: &str = "Kept";
const ASIDE_WIN_E: &str = "WinE";
const ASIDE_DELEGATE: &str = "WinE.DelegateExecute";

/// The current user's registry as switching sees it – a map in the tests.
trait Registry {
    fn get(&self, key: &str, value: Option<&str>) -> Option<String>;
    fn set(&mut self, key: &str, value: Option<&str>, data: &str) -> Result<(), String>;
    /// Gone already is as good.
    fn delete_value(&mut self, key: &str, value: Option<&str>);
    /// The key with everything below it; gone already is as good.
    fn delete_tree(&mut self, key: &str);
}

fn shell(class: &str) -> String {
    format!(r"Software\Classes\{class}\shell")
}

fn verb_command(class: &str) -> String {
    format!(r"{}\{VERB}\command", shell(class))
}

/// The command a folder (or drive) is opened with.
fn open_command(helper: &str, exe: &str, class: &str) -> String {
    // A drive comes as `C:\` – in quotes its backslash would escape the
    // closing one (`C:"`); drives have no spaces.
    let folder = if class == "Drive" { "%1" } else { "\"%1\"" };
    format!("\"{helper}\" {OPEN_ARG} \"{exe}\" {folder}")
}

/// The command Win+E starts (Windows that still ask the registry for it).
fn win_e_command(helper: &str, exe: &str) -> String {
    format!("\"{helper}\" {OPEN_ARG} \"{exe}\"")
}

/// The platzwart.exe one of our commands opens folders with – also one of
/// older versions, which named it directly (`"…\platzwart.exe" "%1"`).
fn exe_of(command: &str) -> Option<&str> {
    /// The text in the quotes `text` starts with, and what follows them.
    fn quoted(text: &str) -> Option<(&str, &str)> {
        text.strip_prefix('"')?.split_once('"')
    }
    let (first, rest) = quoted(command)?;
    match rest.trim_start().strip_prefix(OPEN_ARG) {
        Some(rest) => quoted(rest.trim_start()).map(|(exe, _)| exe),
        None => first.to_ascii_lowercase().ends_with("platzwart.exe").then_some(first),
    }
}

/// Whether Platzwart opens folders: its verb is there – also when the
/// platzwart.exe it names is no more (see `put_right`).
fn is_on(reg: &impl Registry) -> bool {
    reg.get(&verb_command("Directory"), None).is_some()
}

/// Keeps what another program had set for folders, drives and Win+E aside
/// (only the first time: later it is Platzwart's own).
fn keep_aside(reg: &mut impl Registry) -> Result<(), String> {
    if reg.get(ASIDE, Some(KEPT)).is_some() {
        return Ok(());
    }
    for class in CLASSES {
        if let Some(verb) = reg.get(&shell(class), None).filter(|verb| verb != VERB) {
            reg.set(ASIDE, Some(class), &verb)?;
        }
    }
    if let Some(command) = reg.get(WIN_E_COMMAND, None).filter(|command| exe_of(command).is_none()) {
        reg.set(ASIDE, Some(ASIDE_WIN_E), &command)?;
        if let Some(delegate) = reg.get(WIN_E_COMMAND, Some(DELEGATE)) {
            reg.set(ASIDE, Some(ASIDE_DELEGATE), &delegate)?;
        }
    }
    reg.set(ASIDE, Some(KEPT), "1")
}

/// The entries for `exe`, through `helper`; whether any changed.
fn write(reg: &mut impl Registry, helper: &str, exe: &str, label: &str) -> Result<bool, String> {
    let mut wanted: Vec<(String, Option<&str>, String)> = vec![
        (WIN_E_COMMAND.into(), None, win_e_command(helper, exe)),
        // Without this empty value Windows ignores the command.
        (WIN_E_COMMAND.into(), Some(DELEGATE), String::new()),
    ];
    for class in CLASSES {
        let shell = shell(class);
        wanted.push((format!(r"{shell}\{VERB}"), None, label.into()));
        wanted.push((verb_command(class), None, open_command(helper, exe, class)));
        wanted.push((shell, None, VERB.into()));
    }
    let mut changed = false;
    for (key, value, data) in wanted {
        if reg.get(&key, value).as_deref() != Some(data.as_str()) {
            reg.set(&key, value, &data)?;
            changed = true;
        }
    }
    Ok(changed)
}

fn switch_on(reg: &mut impl Registry, helper: &str, exe: &str, label: &str) -> Result<(), String> {
    keep_aside(reg)?;
    write(reg, helper, exe, label).map(drop)
}

/// Removes Platzwart's entries and puts back what was there before.
fn switch_off(reg: &mut impl Registry) {
    for class in CLASSES {
        let shell = shell(class);
        reg.delete_tree(&format!(r"{shell}\{VERB}"));
        if reg.get(&shell, None).as_deref() == Some(VERB) {
            match reg.get(ASIDE, Some(class)) {
                Some(verb) => {
                    reg.set(&shell, None, &verb).ok();
                }
                None => reg.delete_value(&shell, None),
            }
        }
    }
    // Win+E only if it is still Platzwart's.
    if reg.get(WIN_E_COMMAND, None).is_some_and(|command| exe_of(&command).is_some()) {
        match reg.get(ASIDE, Some(ASIDE_WIN_E)) {
            Some(command) => {
                reg.set(WIN_E_COMMAND, None, &command).ok();
                match reg.get(ASIDE, Some(ASIDE_DELEGATE)) {
                    Some(delegate) => {
                        reg.set(WIN_E_COMMAND, Some(DELEGATE), &delegate).ok();
                    }
                    None => reg.delete_value(WIN_E_COMMAND, Some(DELEGATE)),
                }
            }
            None => reg.delete_tree(WIN_E),
        }
    }
    reg.delete_tree(ASIDE);
}

/// At a start of Platzwart: switched on, the entries go through `helper`,
/// with the platzwart.exe they name while that is still there (`exists`),
/// else with `exe`. Whether anything changed.
fn put_right(reg: &mut impl Registry, helper: &str, exe: &str, exists: impl Fn(&str) -> bool) -> Result<bool, String> {
    if !is_on(reg) {
        return Ok(false);
    }
    let named = reg.get(&verb_command("Directory"), None).and_then(|command| exe_of(&command).map(str::to_string));
    let exe = named.filter(|named| exists(named)).unwrap_or_else(|| exe.to_string());
    let label = reg.get(&format!(r"{}\{VERB}", shell("Directory")), None).unwrap_or_else(|| "Platzwart".into());
    write(reg, helper, &exe, &label)
}

/// The folder Platzwart was started with. Entries of older versions passed a
/// drive in quotes, which comes as `C:"` (see `open_command`): `C:\`.
pub fn folder_arg(arg: OsString) -> PathBuf {
    match arg.to_str().and_then(|text| text.strip_suffix('"')) {
        Some(drive) if drive.len() == 2 && drive.ends_with(':') => PathBuf::from(format!("{drive}\\")),
        _ => PathBuf::from(arg),
    }
}

#[cfg(windows)]
mod imp {
    use platzwart_shell::registry;

    /// The current user's registry.
    struct User;

    impl super::Registry for User {
        fn get(&self, key: &str, value: Option<&str>) -> Option<String> {
            registry::get(key, value)
        }
        fn set(&mut self, key: &str, value: Option<&str>, data: &str) -> Result<(), String> {
            registry::set(key, value, data).map_err(|e| e.to_string())
        }
        fn delete_value(&mut self, key: &str, value: Option<&str>) {
            let _ = registry::delete_value(key, value);
        }
        fn delete_tree(&mut self, key: &str) {
            let _ = registry::delete_tree(key);
        }
    }

    fn exe() -> Result<String, String> {
        std::env::current_exe().map(|p| p.display().to_string()).map_err(|e| e.to_string())
    }

    pub fn is_enabled() -> bool {
        super::is_on(&User)
    }

    pub fn set_enabled(on: bool, label: &str) -> Result<(), String> {
        if on {
            let helper = crate::win_e::helper()?;
            super::switch_on(&mut User, &helper.display().to_string(), &exe()?, label)?;
        } else {
            super::switch_off(&mut User);
            crate::win_e::remove_helper_unless_needed();
        }
        registry::associations_changed();
        Ok(())
    }

    /// Platzwart started: switched on, the entries reach a helper and a
    /// platzwart.exe that are there (see `super::put_right`).
    pub fn repair() {
        if !super::is_on(&User) {
            return;
        }
        let (Ok(helper), Ok(exe)) = (crate::win_e::helper(), exe()) else { return };
        let exists = |path: &str| std::path::Path::new(path).is_file();
        if super::put_right(&mut User, &helper.display().to_string(), &exe, exists) == Ok(true) {
            registry::associations_changed();
        }
    }
}

#[cfg(windows)]
pub use imp::{is_enabled, repair, set_enabled};

#[cfg(not(windows))]
pub fn is_enabled() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_enabled(_: bool, _: &str) -> Result<(), String> {
    Err("only on Windows".into())
}

#[cfg(not(windows))]
pub fn repair() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A registry in memory – the user's real one stays untouched. Keys
    /// compare without case, as Windows does.
    #[derive(Default, Debug, PartialEq)]
    struct Map(BTreeMap<(String, String), String>);

    fn at(key: &str, value: Option<&str>) -> (String, String) {
        (key.to_lowercase(), value.unwrap_or("").to_lowercase())
    }

    impl Registry for Map {
        fn get(&self, key: &str, value: Option<&str>) -> Option<String> {
            self.0.get(&at(key, value)).cloned()
        }
        fn set(&mut self, key: &str, value: Option<&str>, data: &str) -> Result<(), String> {
            self.0.insert(at(key, value), data.into());
            Ok(())
        }
        fn delete_value(&mut self, key: &str, value: Option<&str>) {
            self.0.remove(&at(key, value));
        }
        fn delete_tree(&mut self, key: &str) {
            let key = key.to_lowercase();
            let below = format!("{key}\\");
            self.0.retain(|(k, _), _| *k != key && !k.starts_with(&below));
        }
    }

    const HELPER: &str = r"C:\Users\A B\AppData\Local\Platzwart\platzwart-win-e.exe";
    const EXE: &str = r"D:\Tools\Platzwart-2026.1208\platzwart.exe";

    #[test]
    fn folders_and_drives_open_through_the_helper() {
        let mut reg = Map::default();
        switch_on(&mut reg, HELPER, EXE, "Open in Platzwart").unwrap();
        assert!(is_on(&reg));
        assert_eq!(
            reg.get(&verb_command("Directory"), None).unwrap(),
            format!(r#""{HELPER}" --open "{EXE}" "%1""#)
        );
        // `"C:\"` would come as `C:"`.
        assert_eq!(reg.get(&verb_command("Drive"), None).unwrap(), format!(r#""{HELPER}" --open "{EXE}" %1"#));
        assert_eq!(reg.get(WIN_E_COMMAND, None).unwrap(), format!(r#""{HELPER}" --open "{EXE}""#));
        assert_eq!(reg.get(WIN_E_COMMAND, Some(DELEGATE)).as_deref(), Some(""));
        for class in CLASSES {
            assert_eq!(reg.get(&shell(class), None).as_deref(), Some(VERB));
            assert_eq!(reg.get(&format!(r"{}\{VERB}", shell(class)), None).as_deref(), Some("Open in Platzwart"));
        }
        for class in CLASSES {
            assert_eq!(exe_of(&reg.get(&verb_command(class), None).unwrap()), Some(EXE));
        }
        assert_eq!(exe_of(&reg.get(WIN_E_COMMAND, None).unwrap()), Some(EXE));
    }

    /// Switched off, nothing of Platzwart's is left – what was not there
    /// before is gone.
    #[test]
    fn switched_off_nothing_is_left() {
        let mut reg = Map::default();
        switch_on(&mut reg, HELPER, EXE, "Open in Platzwart").unwrap();
        switch_off(&mut reg);
        assert_eq!(reg, Map::default());
        assert!(!is_on(&reg));
    }

    /// Another file manager's entries come back – also after switching on
    /// twice (the second time Platzwart's own are there, not kept aside).
    #[test]
    fn what_was_there_comes_back() {
        let mut before = Map::default();
        before.set(&shell("Directory"), None, "opus").unwrap();
        before.set(r"Software\Classes\Directory\shell\opus\command", None, r#""C:\Opus\dopusrt.exe" /cmd Go "%1""#).unwrap();
        before.set(WIN_E_COMMAND, None, r#""C:\Opus\dopusrt.exe" /open"#).unwrap();
        before.set(r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\InProcServer32", None, "x.dll").unwrap();
        let mut reg = Map(before.0.clone());
        switch_on(&mut reg, HELPER, EXE, "Open in Platzwart").unwrap();
        assert_eq!(reg.get(&shell("Directory"), None).as_deref(), Some(VERB));
        switch_on(&mut reg, HELPER, EXE, "Open in Platzwart").unwrap();
        switch_off(&mut reg);
        assert_eq!(reg, before);
    }

    /// Win+E taken over by another program meanwhile stays with it.
    #[test]
    fn win_e_taken_meanwhile_stays() {
        let mut reg = Map::default();
        switch_on(&mut reg, HELPER, EXE, "Open in Platzwart").unwrap();
        reg.set(WIN_E_COMMAND, None, r#""C:\Other\other.exe""#).unwrap();
        switch_off(&mut reg);
        assert_eq!(reg.get(WIN_E_COMMAND, None).as_deref(), Some(r#""C:\Other\other.exe""#));
        assert!(!is_on(&reg));
    }

    /// Entries of an older version (platzwart.exe named directly) or for a
    /// platzwart.exe that is gone are put right at a start; those that are
    /// right stay untouched.
    #[test]
    fn a_start_puts_the_entries_right() {
        let old = r"D:\Tools\Platzwart-2026.1205\platzwart.exe";
        let mut reg = Map::default();
        assert_eq!(put_right(&mut reg, HELPER, EXE, |_| true), Ok(false), "switched off: nothing");
        assert_eq!(reg, Map::default());

        for class in CLASSES {
            reg.set(&shell(class), None, VERB).unwrap();
            reg.set(&format!(r"{}\{VERB}", shell(class)), None, "In Platzwart öffnen").unwrap();
            reg.set(&verb_command(class), None, &format!(r#""{old}" "%1""#)).unwrap();
        }
        reg.set(WIN_E_COMMAND, None, &format!(r#""{old}""#)).unwrap();
        reg.set(WIN_E_COMMAND, Some(DELEGATE), "").unwrap();
        assert!(is_on(&reg));

        // The old folder still there: it stays the one, through the helper.
        let mut still = Map(reg.0.clone());
        assert_eq!(put_right(&mut still, HELPER, EXE, |path| path == old), Ok(true));
        assert_eq!(still.get(&verb_command("Drive"), None).unwrap(), format!(r#""{HELPER}" --open "{old}" %1"#));
        assert_eq!(still.get(&format!(r"{}\{VERB}", shell("Drive")), None).as_deref(), Some("In Platzwart öffnen"));

        // Gone: this one.
        assert_eq!(put_right(&mut reg, HELPER, EXE, |path| path == EXE), Ok(true));
        assert_eq!(reg.get(&verb_command("Directory"), None).unwrap(), format!(r#""{HELPER}" --open "{EXE}" "%1""#));
        assert_eq!(reg.get(WIN_E_COMMAND, None).unwrap(), format!(r#""{HELPER}" --open "{EXE}""#));
        assert_eq!(put_right(&mut reg, HELPER, EXE, |path| path == EXE), Ok(false), "right already");
    }

    #[test]
    fn the_exe_is_read_from_a_command() {
        assert_eq!(exe_of(&open_command(HELPER, EXE, "Directory")), Some(EXE));
        assert_eq!(exe_of(&win_e_command(HELPER, EXE)), Some(EXE));
        assert_eq!(exe_of(r#""D:\x\platzwart.exe" "%1""#), Some(r"D:\x\platzwart.exe"));
        assert_eq!(exe_of(r#""D:\x\Platzwart.EXE""#), Some(r"D:\x\Platzwart.EXE"));
        assert_eq!(exe_of(r#""C:\Opus\dopusrt.exe" /cmd Go "%1""#), None);
        assert_eq!(exe_of(""), None);
    }

    #[test]
    fn a_drive_in_quotes_comes_as_its_root() {
        assert_eq!(folder_arg("C:\"".into()), PathBuf::from(r"C:\"));
        assert_eq!(folder_arg(r"C:\".into()), PathBuf::from(r"C:\"));
        assert_eq!(folder_arg(r"C:\Users\A B".into()), PathBuf::from(r"C:\Users\A B"));
        assert_eq!(folder_arg(r#"C:\a""#.into()), PathBuf::from(r#"C:\a""#));
    }
}
