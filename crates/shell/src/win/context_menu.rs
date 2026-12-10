//! Explorer's context menu (`IContextMenu`) for files and folders: its
//! entries read into a plain tree, and an entry run later on request.
//!
//! The menu is built like Explorer does it: the items are parsed into ID
//! lists, their folder hands out the `IContextMenu`, which fills a Win32 menu
//! (also with entries of installed programs: "Edit with Notepad++", 7-Zip,
//! Git, …). Submenus that fill themselves only when opened ("Send to") are
//! asked to do so through `IContextMenu2`.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_NORMAL, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, GCS_VERBW, IContextMenu, IContextMenu2, IShellFolder,
    ILFindLastID, ILFree, SHBindToParent, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemInfoW, HMENU, MENUITEMINFOW, MFS_DISABLED, MFT_OWNERDRAW,
    MFT_SEPARATOR, MIIM_BITMAP, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, SW_SHOWNORMAL, WM_INITMENUPOPUP,
};
use windows::core::{Interface as _, PCSTR, PCWSTR, PSTR, PWSTR};

use super::{com, icon};
use crate::{Icon, MenuEntry};

/// The command ids handed to the menu: `FIRST..=LAST`.
const FIRST: u32 = 1;
const LAST: u32 = 0x7FFF;
/// `CMIC_MASK_UNICODE` and `CMIC_MASK_NOASYNC` (= the `SEE_MASK_` values).
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
const CMIC_MASK_NOASYNC: u32 = 0x0000_0100;

/// Verbs Platzwart offers itself (with undo and its own dialogs, or the
/// same thing under its own name).
const OWN_VERBS: &[&str] =
    &["cut", "copy", "paste", "delete", "rename", "properties", "open", "openas", "copyaspath", "pintohome"];

pub(crate) struct ShellMenu {
    menu: IContextMenu,
    hmenu: HMENU,
    entries: Vec<MenuEntry>,
    /// The entries' folder (NUL-terminated UTF-16): the working folder of
    /// what a command starts, as in Explorer.
    folder: Option<Vec<u16>>,
}

impl ShellMenu {
    pub(crate) fn new(paths: &[PathBuf], window: isize) -> io::Result<Self> {
        com::ensure_initialized();
        let first = paths.first().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no paths"))?;
        // Only entries of one folder share a menu (Explorer's rule, too).
        let parent = first.parent();
        let paths: Vec<&PathBuf> = paths.iter().filter(|p| p.parent() == parent).collect();
        let folder = parent.filter(|dir| !dir.as_os_str().is_empty()).map(|dir| dir.as_os_str().encode_wide().chain([0]).collect());

        let pidls = IdLists::parse(&paths)?;
        let hwnd = HWND(window as *mut _);
        // SAFETY: the ID lists are valid absolute PIDLs owned by `pidls`
        // (alive until the end of this function; the folder copies what it
        // keeps); the children are pointers into them.
        let menu: IContextMenu = unsafe {
            let folder: IShellFolder = SHBindToParent(pidls.0[0], None).map_err(to_io)?;
            let children: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|&p| ILFindLastID(p) as *const _).collect();
            folder.GetUIObjectOf(hwnd, &children, None).map_err(to_io)?
        };
        // SAFETY: a fresh popup menu, filled by the context menu handler and
        // destroyed in `Drop`.
        let hmenu = unsafe { CreatePopupMenu().map_err(to_io)? };
        // SAFETY: `hmenu` is valid; the id range is ours.
        let filled = unsafe { menu.QueryContextMenu(hmenu, 0, FIRST, LAST, CMF_NORMAL) };
        if filled.is_err() {
            // SAFETY: created above, not used afterwards.
            unsafe {
                let _ = DestroyMenu(hmenu);
            }
            return Err(to_io(filled.into()));
        }
        let entries = tidy(Filled { menu: &menu, first: FIRST, last: LAST }.read(hmenu, 0));
        Ok(Self { menu, hmenu, entries, folder })
    }

    pub(crate) fn entries(&self) -> &[MenuEntry] {
        &self.entries
    }

    pub(crate) fn invoke(&self, id: u32, window: isize) -> io::Result<()> {
        Filled { menu: &self.menu, first: FIRST, last: LAST }.invoke(id, self.folder.as_deref(), window)
    }
}

/// A shell menu handler (`IContextMenu`) that filled a Win32 menu with the
/// command ids `first..=last`: what [`ShellMenu`] reads, and each of the
/// drag-and-drop handlers of a drop menu (see `drop_menu`).
pub(super) struct Filled<'a> {
    pub(super) menu: &'a IContextMenu,
    pub(super) first: u32,
    pub(super) last: u32,
}

impl Filled<'_> {
    /// Runs the entry with `id` (one the handler handed out) – in `folder`
    /// (NUL-terminated UTF-16), the working folder of what it starts.
    pub(super) fn invoke(&self, id: u32, folder: Option<&[u16]>, window: isize) -> io::Result<()> {
        let offset = id
            .checked_sub(self.first)
            .filter(|_| id <= self.last)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no such entry"))?;
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE | CMIC_MASK_NOASYNC,
            hwnd: HWND(window as *mut _),
            // An id instead of a verb: MAKEINTRESOURCE(offset).
            lpVerb: PCSTR(offset as usize as *const u8),
            lpVerbW: PCWSTR(offset as usize as *const u16),
            nShow: SW_SHOWNORMAL.0,
            // With CMIC_MASK_UNICODE the handlers read the wide fields.
            lpDirectoryW: folder.map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
            ..Default::default()
        };
        // SAFETY: the menu that handed out the id is alive (borrowed),
        // `info` is fully initialized and outlives the call, as does the
        // folder it points to (borrowed).
        unsafe { self.menu.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO).map_err(to_io) }
    }

    /// The entries of `hmenu` (at `depth`, to stop at silly nesting).
    pub(super) fn read(&self, hmenu: HMENU, depth: usize) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        // SAFETY: `hmenu` is the menu filled above or one of its submenus.
        let count = unsafe { GetMenuItemCount(Some(hmenu)) }.max(0) as u32;
        for position in 0..count {
            let mut text = [0u16; 512];
            let mut item = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP,
                dwTypeData: PWSTR(text.as_mut_ptr()),
                cch: text.len() as u32 - 1,
                ..Default::default()
            };
            // SAFETY: `item` describes `text` as its buffer, both outlive the call.
            if unsafe { GetMenuItemInfoW(hmenu, position, true, &mut item) }.is_err() {
                continue;
            }
            if item.fType.0 & MFT_SEPARATOR.0 != 0 {
                entries.push(MenuEntry::Separator);
                continue;
            }
            let label = String::from_utf16_lossy(&text[..item.cch as usize]);
            let mut label = clean_label(&label);
            if label.is_empty() && item.fType.0 & MFT_OWNERDRAW.0 != 0 {
                label = self.verb(item.wID).unwrap_or_default();
            }
            if label.is_empty() {
                continue;
            }
            let icon = bitmap_icon(item.hbmpItem.0);
            if !item.hSubMenu.is_invalid() {
                if depth >= 4 {
                    continue;
                }
                // Let submenus that fill on opening ("Send to") fill now.
                if let Ok(menu2) = self.menu.cast::<IContextMenu2>() {
                    // SAFETY: what a menu owner window would forward on opening.
                    unsafe {
                        let _ = menu2.HandleMenuMsg(
                            WM_INITMENUPOPUP,
                            WPARAM(item.hSubMenu.0 as usize),
                            LPARAM(position as isize),
                        );
                    }
                }
                let children = self.read(item.hSubMenu, depth + 1);
                if !children.is_empty() {
                    entries.push(MenuEntry::Submenu { label, icon, entries: children });
                }
                continue;
            }
            if !(self.first..=self.last).contains(&item.wID) {
                continue;
            }
            if self.verb(item.wID).is_some_and(|verb| OWN_VERBS.contains(&verb.to_lowercase().as_str())) {
                continue;
            }
            entries.push(MenuEntry::Item { id: item.wID, label, icon, enabled: item.fState.0 & MFS_DISABLED.0 == 0 });
        }
        entries
    }

    /// The language-independent verb of an entry (`open`, `edit`, …), if it has one.
    fn verb(&self, id: u32) -> Option<String> {
        let offset = id.checked_sub(self.first).filter(|_| id <= self.last)?;
        let mut buffer = [0u16; 128];
        // SAFETY: GCS_VERBW writes at most `cchmax` UTF-16 units into `buffer`.
        unsafe {
            self.menu
                .GetCommandString(offset as usize, GCS_VERBW, None, PSTR(buffer.as_mut_ptr() as *mut u8), buffer.len() as u32 - 1)
                .ok()?;
        }
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        let verb = String::from_utf16_lossy(&buffer[..len]);
        (!verb.is_empty()).then_some(verb)
    }
}

impl Drop for ShellMenu {
    fn drop(&mut self) {
        // SAFETY: created in `new`, destroyed once.
        unsafe {
            let _ = DestroyMenu(self.hmenu);
        }
    }
}

/// Absolute ID lists of paths, freed on drop.
pub(super) struct IdLists(pub(super) Vec<*mut ITEMIDLIST>);

impl IdLists {
    pub(super) fn parse(paths: &[&PathBuf]) -> io::Result<Self> {
        let mut lists = IdLists(Vec::with_capacity(paths.len()));
        for path in paths {
            let wide: Vec<u16> = OsStr::new(path.as_os_str()).encode_wide().chain([0]).collect();
            let mut pidl = std::ptr::null_mut();
            // SAFETY: NUL-terminated path; on success `pidl` is ours to free.
            unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>, &mut pidl, 0, None).map_err(to_io)? };
            lists.0.push(pidl);
        }
        Ok(lists)
    }
}

impl Drop for IdLists {
    fn drop(&mut self) {
        for &pidl in &self.0 {
            // SAFETY: allocated by SHParseDisplayName, freed once.
            unsafe { ILFree(Some(pidl)) };
        }
    }
}

/// The picture of a menu item, unless it is one of the predefined `HBMMENU_`
/// values (small numbers, -1 for "drawn by the owner").
fn bitmap_icon(bitmap: *mut std::ffi::c_void) -> Option<Icon> {
    let value = bitmap as isize;
    if (-1..=11).contains(&value) {
        return None;
    }
    icon::menu_bitmap_to_icon(bitmap)
}

/// `&Öffnen mit\tStrg+O` → `Öffnen mit` (`&&` stays one `&`).
fn clean_label(label: &str) -> String {
    let label = label.split('\t').next().unwrap_or_default();
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// No separators at the ends or twice in a row (left by dropped entries).
pub(super) fn tidy(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let mut out: Vec<MenuEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry = match entry {
            MenuEntry::Submenu { label, icon, entries } => MenuEntry::Submenu { label, icon, entries: tidy(entries) },
            other => other,
        };
        let separator = matches!(entry, MenuEntry::Separator);
        if separator && out.last().is_none_or(|last| matches!(last, MenuEntry::Separator)) {
            continue;
        }
        out.push(entry);
    }
    while matches!(out.last(), Some(MenuEntry::Separator)) {
        out.pop();
    }
    out
}

pub(super) fn to_io(err: windows::core::Error) -> io::Error {
    io::Error::other(err.message())
}

#[cfg(test)]
mod tests {
    use super::clean_label;

    #[test]
    fn labels_lose_accelerators() {
        assert_eq!(clean_label("&Öffnen mit\tStrg+O"), "Öffnen mit");
        assert_eq!(clean_label("Kopieren && Einfügen"), "Kopieren & Einfügen");
        assert_eq!(clean_label("Edit with &Notepad++"), "Edit with Notepad++");
    }
}
