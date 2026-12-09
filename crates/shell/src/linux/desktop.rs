//! Opening files with `xdg-open`; showing them in the desktop's file
//! manager and its properties dialog over D-Bus
//! (`org.freedesktop.FileManager1`, which Files/Nautilus, Dolphin, Nemo,
//! Caja and Thunar answer).

use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::Child;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::freedesktop;

const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const FILE_MANAGER_PATH: &str = "/org/freedesktop/FileManager1";

/// A program started here and still to be waited for.
pub(crate) struct Handle(Mutex<Child>);

pub(crate) fn wait(process: Option<&Handle>, at_most: Duration) -> bool {
    let Some(Handle(child)) = process else {
        std::thread::sleep(at_most);
        return false;
    };
    let until = Instant::now() + at_most;
    loop {
        if let Ok(Some(_)) = child.lock().unwrap_or_else(PoisonError::into_inner).try_wait() {
            return true;
        }
        let now = Instant::now();
        if now >= until {
            return false;
        }
        std::thread::sleep((until - now).min(Duration::from_millis(50)));
    }
}

/// `xdg-open`, waited for: it hands the file to the desktop's program for
/// it and ends (which program, the desktop does not tell).
pub(crate) fn open(path: &Path, _show: crate::Show) -> io::Result<Option<Handle>> {
    run(freedesktop::open_command(path))?;
    Ok(None)
}

/// Runs `command` to its end; what it says on failure is the error.
fn run(mut command: std::process::Command) -> io::Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command.output()?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(io::Error::other(if said.is_empty() { format!("{program}: {}", output.status) } else { format!("{program}: {said}") }))
}

/// The file manager shows `path` selected in its folder; where none answers
/// on the bus, the folder opens with `xdg-open`.
pub(crate) fn reveal(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    match call_file_manager("ShowItems", &path) {
        Ok(()) => Ok(()),
        Err(_) => run(freedesktop::open_command(path.parent().unwrap_or(&path))),
    }
}

pub(crate) fn properties(path: &Path) -> io::Result<()> {
    call_file_manager("ShowItemProperties", &std::path::absolute(path)?)
}

/// Whether a file manager answers on the session bus (running, or started
/// by the bus when asked) – asked once, then remembered.
pub(crate) fn has_properties() -> bool {
    static ANSWERS: OnceLock<bool> = OnceLock::new();
    *ANSWERS.get_or_init(|| file_manager_on_bus().unwrap_or(false))
}

fn file_manager_on_bus() -> zbus::Result<bool> {
    let connection = zbus::blocking::Connection::session()?;
    let bus = zbus::blocking::fdo::DBusProxy::new(&connection)?;
    if bus.name_has_owner(FILE_MANAGER.try_into()?)? {
        return Ok(true);
    }
    Ok(bus.list_activatable_names()?.iter().any(|name| name.as_str() == FILE_MANAGER))
}

/// `method(uris, startup_id)` of the file manager, for `path`.
fn call_file_manager(method: &str, path: &Path) -> io::Result<()> {
    let uris = vec![freedesktop::file_uri(path.as_os_str().as_bytes())];
    let connection = zbus::blocking::Connection::session().map_err(io::Error::other)?;
    connection
        .call_method(Some(FILE_MANAGER), FILE_MANAGER_PATH, Some(FILE_MANAGER), method, &(uris, ""))
        .map_err(io::Error::other)?;
    Ok(())
}
