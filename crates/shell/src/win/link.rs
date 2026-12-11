//! Shortcuts (`.lnk`), made as Explorer's "Create shortcuts here" makes
//! them: named by the shell ("Bericht.docx - Verknüpfung.lnk", a free name),
//! pointing at the item's ID list, a file's own folder as the working
//! folder. A shortcut dropped gets copied (the shell says so: a link to a
//! link is no use).

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::UI::Shell::{IShellLinkW, SHGetNewLinkInfoW, ShellLink};
use windows::core::{BOOL, Interface as _, PCWSTR};

use super::com;
use super::context_menu::{IdLists, to_io};

fn wide(path: &Path) -> Vec<u16> {
    OsStr::new(path.as_os_str()).encode_wide().chain([0]).collect()
}

pub(crate) fn create_link(target: &Path, folder: &Path) -> io::Result<PathBuf> {
    com::ensure_initialized();
    let (target_w, folder_w) = (wide(target), wide(folder));
    let mut name = [0u16; 260];
    let mut must_copy = BOOL(0);
    // SAFETY: NUL-terminated strings; `name` holds MAX_PATH units.
    let named = unsafe { SHGetNewLinkInfoW(PCWSTR(target_w.as_ptr()), PCWSTR(folder_w.as_ptr()), &mut name, &mut must_copy, 0) };
    if !named.as_bool() {
        return Err(io::Error::other(format!("no name for a shortcut to {}", target.display())));
    }
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    let named = PathBuf::from(OsString::from_wide(&name[..len]));
    // The shell gives the whole path; a bare name goes into the folder.
    let link = if named.is_absolute() { named } else { folder.join(named) };
    if must_copy.as_bool() {
        std::fs::copy(target, &link)?;
        return Ok(link);
    }
    let target_ids = IdLists::parse(&[&target.to_path_buf()])?;
    // SAFETY: a plain COM activation on a thread with COM initialized.
    let shell_link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.map_err(to_io)?;
    // SAFETY: the ID list is valid and alive during the call (the link copies it).
    unsafe { shell_link.SetIDList(target_ids.0[0]) }.map_err(to_io)?;
    if !target.is_dir()
        && let Some(parent) = target.parent()
    {
        let parent = wide(parent);
        // SAFETY: a NUL-terminated path, alive during the call.
        unsafe { shell_link.SetWorkingDirectory(PCWSTR(parent.as_ptr())) }.map_err(to_io)?;
    }
    let file: IPersistFile = shell_link.cast().map_err(to_io)?;
    let link_w = wide(&link);
    // SAFETY: a NUL-terminated path, alive during the call.
    unsafe { file.Save(PCWSTR(link_w.as_ptr()), true) }.map_err(to_io)?;
    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::create_link;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, SHGetPathFromIDListW, ShellLink};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::core::{Interface as _, PCWSTR};

    /// Where a shortcut points.
    fn target_of(link: &std::path::Path) -> std::path::PathBuf {
        super::com::ensure_initialized();
        // SAFETY: plain COM calls on a thread with COM initialized; the
        // buffers outlive them.
        unsafe {
            let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            let file: IPersistFile = shell_link.cast().unwrap();
            let wide = super::wide(link);
            file.Load(PCWSTR(wide.as_ptr()), STGM_READ).unwrap();
            let ids: *mut ITEMIDLIST = shell_link.GetIDList().unwrap();
            let mut path = [0u16; 260];
            assert!(SHGetPathFromIDListW(ids, &mut path).as_bool());
            CoTaskMemFree(Some(ids as *const _));
            let len = path.iter().position(|&c| c == 0).unwrap();
            std::path::PathBuf::from(String::from_utf16_lossy(&path[..len]))
        }
    }

    /// A shortcut to a file, and a second one beside it with another name,
    /// both pointing at the file; a shortcut dropped is copied.
    #[test]
    fn shortcuts_point_at_their_target() {
        let root = std::env::temp_dir().join(format!("platzwart-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ziel")).unwrap();
        // As the shell gives the target back: the long names.
        let root = super::super::long_path(&root);
        let file = root.join("Bericht.txt");
        std::fs::write(&file, "x").unwrap();

        let first = create_link(&file, &root.join("ziel")).unwrap();
        let second = create_link(&file, &root.join("ziel")).unwrap();
        let lower = |p: &std::path::Path| p.to_string_lossy().to_lowercase();
        for link in [&first, &second] {
            assert_eq!(link.parent(), Some(root.join("ziel").as_path()));
            assert!(lower(link).ends_with(".lnk"), "{link:?}");
            assert!(link.file_name().unwrap().to_string_lossy().starts_with("Bericht"), "{link:?}");
            assert_eq!(lower(&target_of(link)), lower(&file));
        }
        assert_ne!(first, second, "a free name each time");

        // A shortcut dropped elsewhere: copied, not linked again.
        std::fs::create_dir_all(root.join("weiter")).unwrap();
        let copied = create_link(&first, &root.join("weiter")).unwrap();
        assert_eq!(std::fs::read(&copied).unwrap(), std::fs::read(&first).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }
}
