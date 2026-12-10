//! The entries programs add to Explorer's menu of a drop with the right
//! mouse button – 7-Zip's "Extract here", WinRAR's, Git's "Move versioned
//! items here" …: the drag-and-drop handlers registered under
//! `shellex\DragDropHandlers` of folders (`Directory`, `Folder`) and
//! drives (`Drive`). Each one is told the target folder and the items
//! dropped (as the shell's data object for them) and fills a menu of its
//! own, as Explorer does it; an entry chosen runs in the handler that
//! offered it.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW};
use windows::Win32::UI::Shell::{CMF_NORMAL, IContextMenu, IShellExtInit};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, HMENU};
use windows::core::{GUID, Interface as _, PCWSTR, PWSTR};

use super::com;
use super::context_menu::{Filled, IdLists, tidy};
use super::drag::data_object;
use crate::MenuEntry;

/// The command ids each handler gets: `first..first + SPAN - 1`, the
/// handlers one after the other.
const SPAN: u32 = 0x1000;

/// One handler and the menu it filled.
struct Handler {
    menu: IContextMenu,
    hmenu: HMENU,
    first: u32,
}

impl Drop for Handler {
    fn drop(&mut self) {
        // SAFETY: created for this handler, destroyed once.
        unsafe {
            let _ = DestroyMenu(self.hmenu);
        }
    }
}

pub(crate) struct DropMenu {
    handlers: Vec<Handler>,
    entries: Vec<MenuEntry>,
    /// The target folder (NUL-terminated UTF-16): where what they start
    /// works.
    folder: Vec<u16>,
    /// The classes' keys the handlers were made for, open while they live.
    keys: Vec<HKEY>,
}

impl DropMenu {
    pub(crate) fn new(paths: &[PathBuf], dest: &Path) -> io::Result<Self> {
        com::ensure_initialized();
        let data = data_object(paths)?;
        let target = dest.to_path_buf();
        let folder_ids = IdLists::parse(&[&target])?;
        let folder: Vec<u16> = OsStr::new(dest.as_os_str()).encode_wide().chain([0]).collect();
        let mut menu = Self { handlers: Vec::new(), entries: Vec::new(), folder, keys: Vec::new() };
        let mut seen: Vec<GUID> = Vec::new();
        for class in classes(dest) {
            let Some(key) = open(HKEY_CLASSES_ROOT, class) else { continue };
            menu.keys.push(key);
            for clsid in handlers_of(key) {
                if seen.contains(&clsid) {
                    continue;
                }
                seen.push(clsid);
                let first = 1 + menu.handlers.len() as u32 * SPAN;
                let Some(handler) = Handler::new(&clsid, key, folder_ids.0[0], &data, first) else { continue };
                let entries = tidy(Filled { menu: &handler.menu, first, last: first + SPAN - 1 }.read(handler.hmenu, 0));
                if entries.is_empty() {
                    continue;
                }
                if !menu.entries.is_empty() {
                    menu.entries.push(MenuEntry::Separator);
                }
                menu.entries.extend(entries);
                menu.handlers.push(handler);
            }
        }
        Ok(menu)
    }

    pub(crate) fn entries(&self) -> &[MenuEntry] {
        &self.entries
    }

    pub(crate) fn invoke(&self, id: u32, window: isize) -> io::Result<()> {
        let handler = self
            .handlers
            .get(handler_of(id).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no such entry"))?)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no such entry"))?;
        let filled = Filled { menu: &handler.menu, first: handler.first, last: handler.first + SPAN - 1 };
        filled.invoke(id, Some(&self.folder), window)
    }
}

impl Drop for DropMenu {
    fn drop(&mut self) {
        // The handlers first: they were given the keys.
        self.handlers.clear();
        for &key in &self.keys {
            // SAFETY: opened in `new`, closed once.
            unsafe {
                let _ = RegCloseKey(key);
            }
        }
    }
}

impl Handler {
    /// The handler `clsid`, told about the drop (`folder`: the target's ID
    /// list, `data`: what is dropped; `key`: its class's key), with the menu
    /// it filled – `None` if it cannot be made or offers nothing.
    fn new(clsid: &GUID, key: HKEY, folder: *const windows::Win32::UI::Shell::Common::ITEMIDLIST, data: &IDataObject, first: u32) -> Option<Self> {
        // SAFETY: a plain COM activation on a thread with COM initialized.
        let init: IShellExtInit = unsafe { CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER) }.ok()?;
        // SAFETY: the folder's ID list and the data object are alive during
        // the call; the handler copies what it keeps (the key stays open
        // while it lives, see `DropMenu::keys`).
        unsafe { init.Initialize(Some(folder), data, Some(key)) }.ok()?;
        let menu: IContextMenu = init.cast().ok()?;
        // SAFETY: a fresh popup menu, destroyed with the handler.
        let hmenu = unsafe { CreatePopupMenu() }.ok()?;
        let handler = Handler { menu, hmenu, first };
        // SAFETY: `hmenu` is valid; the id range is this handler's.
        let filled = unsafe { handler.menu.QueryContextMenu(hmenu, 0, first, first + SPAN - 1, CMF_NORMAL) };
        filled.is_ok().then_some(handler)
    }
}

/// Which handler (its place) an entry's `id` belongs to.
fn handler_of(id: u32) -> Option<usize> {
    id.checked_sub(1).map(|offset| (offset / SPAN) as usize)
}

/// The classes whose drag-and-drop handlers a drop into `dest` gets: those
/// of folders – and of drives, for a drive's top folder (`C:\`).
fn classes(dest: &Path) -> Vec<&'static str> {
    let drive = dest.parent().is_none();
    let mut classes = vec!["Directory", "Folder"];
    if drive {
        classes.push("Drive");
    }
    classes
}

/// The key `name` below `parent`, opened for reading.
fn open(parent: HKEY, name: &str) -> Option<HKEY> {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut key = HKEY::default();
    // SAFETY: a NUL-terminated name and a place for the key.
    let status = unsafe { RegOpenKeyExW(parent, PCWSTR(wide.as_ptr()), Some(0), KEY_READ, &mut key) };
    (status == ERROR_SUCCESS).then_some(key)
}

/// The handlers registered under the class `key`: each subkey of
/// `shellex\DragDropHandlers` is a class id itself or holds one as its
/// default value.
fn handlers_of(key: HKEY) -> Vec<GUID> {
    let Some(handlers) = open(key, r"shellex\DragDropHandlers") else { return Vec::new() };
    let mut found = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: `name` holds `len` units; the other outputs are not wanted.
        let status = unsafe { RegEnumKeyExW(handlers, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
        if status != ERROR_SUCCESS {
            break;
        }
        let name = String::from_utf16_lossy(&name[..len as usize]);
        let clsid = class_id(&name).or_else(|| default_value(handlers, &name).as_deref().and_then(class_id));
        found.extend(clsid);
    }
    // SAFETY: opened above, closed once.
    unsafe {
        let _ = RegCloseKey(handlers);
    }
    found
}

/// `{…}` as a class id (only read, nothing looked up).
fn class_id(text: &str) -> Option<GUID> {
    let inner = text.trim().strip_prefix('{')?.strip_suffix('}')?;
    GUID::try_from(inner).ok()
}

/// The default value (a string) of the subkey `name` of `parent`.
fn default_value(parent: HKEY, name: &str) -> Option<String> {
    let key = open(parent, name)?;
    let mut buffer = [0u16; 128];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: `buffer` holds `size` bytes; the type is not wanted.
    let status = unsafe { RegQueryValueExW(key, PCWSTR::null(), None, None, Some(buffer.as_mut_ptr() as *mut u8), Some(&mut size)) };
    // SAFETY: opened above, closed once.
    unsafe {
        let _ = RegCloseKey(key);
    }
    if status != ERROR_SUCCESS {
        return None;
    }
    let units = (size as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..units]);
    Some(text.trim_end_matches('\0').to_string())
}

#[cfg(test)]
mod tests {
    use super::{SPAN, class_id, classes, handler_of};
    use std::path::Path;

    /// Each handler's entries run in that handler: the ids are told apart
    /// by their range.
    #[test]
    fn ids_find_their_handler() {
        assert_eq!(handler_of(0), None);
        assert_eq!(handler_of(1), Some(0));
        assert_eq!(handler_of(SPAN), Some(0));
        assert_eq!(handler_of(SPAN + 1), Some(1));
        assert_eq!(handler_of(3 * SPAN + 5), Some(3));
    }

    /// A drive's top folder also gets the drives' handlers.
    #[test]
    fn drives_have_their_own_handlers() {
        assert_eq!(classes(Path::new(r"C:\")), ["Directory", "Folder", "Drive"]);
        assert_eq!(classes(Path::new(r"C:\Daten")), ["Directory", "Folder"]);
    }

    /// Subkeys named by their class id are taken as such; names are not.
    #[test]
    fn class_ids_from_names() {
        assert!(class_id("{23170F69-40C1-278A-1000-000100020000}").is_some());
        assert!(class_id("7-Zip").is_none());
        assert!(class_id("{kaputt}").is_none());
    }
}
