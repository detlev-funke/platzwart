//! Dragging files out of Platzwart's window: the shell's own data object for
//! them and its drag loop (`SHDoDragDrop`), as Explorer drags – with the
//! drag image, copy, move or link as the keys held and the target decide,
//! and whatever the target does with them (Explorer, the desktop, a mail,
//! an editor …).

use std::io;
use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{IBindCtx, IDataObject};
use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropSource};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{BHID_DataObject, IShellItemArray, SHCreateShellItemArrayFromIDLists, SHDoDragDrop};

use super::com;
use super::context_menu::{IdLists, to_io};

/// The shell's data object for `paths`, also from different folders (the
/// results of a search): what Explorer hands a drop target.
pub(super) fn data_object(paths: &[PathBuf]) -> io::Result<IDataObject> {
    com::ensure_initialized();
    let paths: Vec<&PathBuf> = paths.iter().collect();
    let pidls = IdLists::parse(&paths)?;
    let lists: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|&p| p as *const _).collect();
    // SAFETY: the ID lists are valid absolute PIDLs, alive (`pidls`) during
    // the call; the item array keeps copies of its own.
    let items: IShellItemArray = unsafe { SHCreateShellItemArrayFromIDLists(&lists) }.map_err(to_io)?;
    // SAFETY: a plain call on a valid item array; no bind context needed.
    unsafe { items.BindToHandler(None::<&IBindCtx>, &BHID_DataObject) }.map_err(to_io)
}

/// Drags `paths` until the mouse button is let go (or Esc): runs the drag's
/// own message loop and only returns then. Must be called on the window's
/// thread while the left button is held. `window`: the window dragged from
/// (`HWND`), or 0. Whether they were dropped somewhere.
pub(crate) fn drag_out(paths: &[PathBuf], window: isize) -> io::Result<bool> {
    let data = data_object(paths)?;
    let hwnd = (window != 0).then_some(HWND(window as *mut _));
    // SAFETY: `data` is a valid data object; without a drop source of our
    // own the shell uses its default one (left button, Esc cancels).
    let effect = unsafe { SHDoDragDrop(hwnd, &data, None::<&IDropSource>, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK) }
        .map_err(to_io)?;
    Ok(effect != DROPEFFECT_NONE)
}

#[cfg(test)]
mod tests {
    use super::data_object;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::ReleaseStgMedium;

    /// The data object of files from two folders holds them all as a file
    /// drop (`CF_HDROP`), the list Explorer and other programs take.
    #[test]
    fn files_from_several_folders_make_one_drop() {
        let root = std::env::temp_dir().join(format!("platzwart-drag-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("eins")).unwrap();
        std::fs::create_dir_all(root.join("zwei")).unwrap();
        // As the shell gives it back: the long names.
        let root = super::super::long_path(&root);
        let paths = [root.join("eins").join("a.txt"), root.join("zwei").join("b.txt"), root.join("zwei")];
        std::fs::write(&paths[0], b"a").unwrap();
        std::fs::write(&paths[1], b"b").unwrap();

        let data = data_object(&paths).unwrap();
        const CF_HDROP: u16 = 15;
        let format =
            FORMATETC { cfFormat: CF_HDROP, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        // SAFETY: a valid format; the medium is released below.
        let mut medium = unsafe { data.GetData(&format) }.unwrap();
        // SAFETY: CF_HDROP in an HGLOBAL is a DROPFILES block.
        let dropped = unsafe { super::super::clipboard::paths_from_hdrop(medium.u.hGlobal.0 as _) };
        // SAFETY: the medium came from GetData and is released once.
        unsafe { ReleaseStgMedium(&mut medium) };
        let _ = std::fs::remove_dir_all(&root);
        let lower = |list: &[std::path::PathBuf]| list.iter().map(|p| p.to_string_lossy().to_lowercase()).collect::<Vec<_>>();
        assert_eq!(lower(&dropped), lower(&paths));
    }
}
