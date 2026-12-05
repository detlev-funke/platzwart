//! Pasting what is not a file on a drive yet: files copied on another
//! computer (a remote desktop, a virtual machine), attachments of a mail,
//! what is inside a ZIP file. The program that copied them puts only their
//! names on the clipboard (`FileGroupDescriptorW`) and hands their content
//! over when asked (`FileContents`). Explorer pastes them by dropping the
//! clipboard's data object on the folder; so does Platzwart, and the shell
//! fetches and writes them – with its own progress and conflict dialogs.

use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::POINTL;
use windows::Win32::System::Com::{IBindCtx, IDataObject};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget, OleGetClipboard, OleInitialize, OleUninitialize,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{BHID_SFUIObject, IDataObjectAsyncCapability, IShellItem, SHCreateItemFromParsingName};
use windows::core::PCWSTR;
use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};

use super::clipboard::{self, has_format, registered_format};
use super::context_menu::to_io;
use super::path;
use crate::VirtualFile;

/// The names of the files (wide and ANSI).
const DESCRIPTOR: &str = "FileGroupDescriptorW";
const DESCRIPTOR_ANSI: &str = "FileGroupDescriptor";
/// Items of the shell, also those not in the file system (a phone).
const ID_LISTS: &str = "Shell IDList Array";

pub(crate) fn virtual_files_from_clipboard() -> Option<Vec<VirtualFile>> {
    let format = registered_format(DESCRIPTOR).ok().filter(|&format| has_format(format))?;
    let bytes = clipboard::clipboard_data(format, usize::MAX).ok()?;
    crate::file_group_descriptor(&bytes).filter(|files| !files.is_empty())
}

pub(crate) fn can_paste_from_clipboard() -> bool {
    [DESCRIPTOR, DESCRIPTOR_ANSI, ID_LISTS].into_iter().filter_map(|name| registered_format(name).ok()).any(has_format)
}

pub(crate) fn paste_from_clipboard(folder: &Path) -> io::Result<bool> {
    let effect = if clipboard::was_cut() { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
    on_ole_thread(folder.to_path_buf(), move |folder| {
        // SAFETY: OLE is initialized on this thread (`on_ole_thread`).
        let data = unsafe { OleGetClipboard() }.map_err(to_io)?;
        drop_into(&folder, &data, effect)
    })
}

/// Runs `work` on a thread of its own with OLE initialized, and waits for it.
pub(super) fn on_ole_thread<T: Send + 'static>(
    folder: PathBuf,
    work: impl FnOnce(PathBuf) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    thread::Builder::new()
        .name("paste".into())
        .spawn(move || {
            // SAFETY: a fresh thread; balanced by OleUninitialize below,
            // after everything OLE handed out (inside `work`) is released.
            unsafe { OleInitialize(None) }.map_err(to_io)?;
            let result = work(folder);
            // SAFETY: balances the successful OleInitialize above.
            unsafe { OleUninitialize() };
            result
        })?
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("the paste stopped unexpectedly")))
}

/// Drops `data` on `folder`, offering `effect` (copy or move), as Explorer
/// does to paste. Returns once the folder has taken it; whether it took
/// anything. Needs OLE on the calling thread.
pub(super) fn drop_into(folder: &Path, data: &IDataObject, effect: DROPEFFECT) -> io::Result<bool> {
    let wide: Vec<u16> = path::shell_path(folder)?.into_iter().chain([0]).collect();
    // SAFETY: `wide` is a NUL-terminated path, alive during the call.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>) }.map_err(to_io)?;
    // SAFETY: a plain call on a valid item; no bind context needed. The UI
    // object of a folder item: what takes a drop on the folder.
    let target: IDropTarget = unsafe { item.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject) }.map_err(to_io)?;
    let (keys, point) = (MODIFIERKEYS_FLAGS(0), POINTL::default());
    let mut offered = effect;
    // SAFETY: valid target and data object; `offered` is a valid DROPEFFECT
    // the target writes what it would do into.
    unsafe { target.DragEnter(data, keys, point, &mut offered) }.map_err(to_io)?;
    if offered == DROPEFFECT_NONE {
        // SAFETY: ends the drag entered above.
        unsafe { target.DragLeave() }.map_err(to_io)?;
        return Ok(false);
    }
    let mut done = effect;
    // SAFETY: as for DragEnter.
    unsafe { target.Drop(data, keys, point, &mut done) }.map_err(to_io)?;
    wait_until_taken(data);
    Ok(done != DROPEFFECT_NONE)
}

/// A program that hands its files over in the background tells when it is
/// done; until then this thread must stay (the data object lives in it) and
/// answer its calls.
fn wait_until_taken(data: &IDataObject) {
    use windows::core::Interface as _;
    let Ok(asynchronous) = data.cast::<IDataObjectAsyncCapability>() else { return };
    // SAFETY: a plain query on a valid object.
    while unsafe { asynchronous.InOperation() }.is_ok_and(|busy| busy.as_bool()) {
        pump_messages();
        thread::sleep(Duration::from_millis(20));
    }
}

fn pump_messages() {
    // SAFETY: MSG is plain data; PeekMessageW fills it for each message of
    // this thread, which is then dispatched as usual.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::ManuallyDrop;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, UNIX_EPOCH};

    use windows::Win32::Foundation::{
        DATA_S_SAMEFORMATETC, DV_E_FORMATETC, DV_E_LINDEX, E_NOTIMPL, E_OUTOFMEMORY, HGLOBAL, OLE_E_ADVISENOTSUPPORTED, S_OK,
    };
    use windows::Win32::System::Com::{
        DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM,
        STGMEDIUM_0, TYMED_HGLOBAL, TYMED_ISTREAM,
    };
    use windows::Win32::System::Ole::DROPEFFECT_COPY;
    use windows::Win32::UI::Shell::{SHCreateMemStream, SHCreateStdEnumFmtEtc};
    use windows_core::{BOOL, HRESULT, Ref, implement};
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    use super::{DESCRIPTOR, drop_into, on_ole_thread};
    use crate::{VirtualFile, file_group_descriptor};
    use crate::win::clipboard::registered_format;

    const FD_ATTRIBUTES: u32 = 0x4;
    const FD_WRITESTIME: u32 = 0x20;
    const FD_FILESIZE: u32 = 0x40;
    const FD_PROGRESSUI: u32 = 0x4000;
    /// 1 January 2020, as a FILETIME and in seconds since 1970.
    const NEW_YEAR_2020: u64 = 132_223_104_000_000_000;
    const NEW_YEAR_2020_UNIX: u64 = 1_577_836_800;

    /// One `FILEDESCRIPTORW`: flags, attributes, last write time, size, name.
    fn descriptor(flags: u32, attributes: u32, written: u64, size: u64, name: &str) -> Vec<u8> {
        let mut bytes = vec![0u8; 592];
        bytes[0..4].copy_from_slice(&flags.to_le_bytes());
        bytes[36..40].copy_from_slice(&attributes.to_le_bytes());
        bytes[56..64].copy_from_slice(&written.to_le_bytes());
        bytes[64..68].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
        bytes[68..72].copy_from_slice(&(size as u32).to_le_bytes());
        for (ix, unit) in name.encode_utf16().enumerate() {
            bytes[72 + ix * 2..74 + ix * 2].copy_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    fn group(descriptors: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = (descriptors.len() as u32).to_le_bytes().to_vec();
        descriptors.iter().for_each(|d| bytes.extend_from_slice(d));
        bytes
    }

    /// The names a remote desktop put on the clipboard when a ZIP file was
    /// copied on the host, as the clipboard card showed them.
    #[test]
    fn names_from_the_descriptor() {
        let from_the_host = group(&[descriptor(FD_ATTRIBUTES | FD_WRITESTIME | FD_FILESIZE | FD_PROGRESSUI, 0x20, 0, 0x020E_4439, "Platzwart-retour.zip")]);
        assert_eq!(from_the_host.len(), 596);
        assert_eq!(
            file_group_descriptor(&from_the_host),
            Some(vec![VirtualFile { path: "Platzwart-retour.zip".into(), is_dir: false, size: Some(34_489_401) }])
        );

        let folder = group(&[
            descriptor(FD_ATTRIBUTES, 0x10, 0, 0, "Ordner"),
            descriptor(0, 0, 0, 0, r"Ordner\ohne Größe.txt"),
            descriptor(FD_FILESIZE, 0, 0, 5 << 32, r"Ordner\groß.bin"),
        ]);
        assert_eq!(
            file_group_descriptor(&folder),
            Some(vec![
                VirtualFile { path: "Ordner".into(), is_dir: true, size: None },
                VirtualFile { path: r"Ordner\ohne Größe.txt".into(), is_dir: false, size: None },
                VirtualFile { path: r"Ordner\groß.bin".into(), is_dir: false, size: Some(5 << 32) },
            ])
        );
        assert_eq!(file_group_descriptor(&folder[..folder.len() - 1]), None, "cut short");
        assert_eq!(file_group_descriptor(&[2, 0]), None);
        assert_eq!(file_group_descriptor(&u32::MAX.to_le_bytes()), None, "a count that cannot be");
    }

    /// A data object as a remote desktop hands one out: the names, and the
    /// content of each file as a stream when asked for it.
    #[implement(IDataObject)]
    struct Remote {
        descriptor_format: u16,
        contents_format: u16,
        descriptor: Vec<u8>,
        contents: Vec<Vec<u8>>,
    }

    impl Remote {
        fn formats(&self) -> Vec<FORMATETC> {
            if self.descriptor.is_empty() {
                return Vec::new();
            }
            let format = |format: u16, tymed: i32, lindex: i32| FORMATETC {
                cfFormat: format,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex,
                tymed: tymed as u32,
            };
            vec![format(self.descriptor_format, TYMED_HGLOBAL.0, -1), format(self.contents_format, TYMED_ISTREAM.0, -1)]
        }

        /// The content of file `lindex`, if asked for in a way it is given.
        fn has(&self, format: &FORMATETC) -> Result<(), HRESULT> {
            let offered = self.formats().into_iter().find(|f| f.cfFormat == format.cfFormat).ok_or(DV_E_FORMATETC)?;
            if format.tymed & offered.tymed == 0 {
                return Err(DV_E_FORMATETC);
            }
            if format.cfFormat == self.contents_format && !(0..self.contents.len() as i32).contains(&format.lindex) {
                return Err(DV_E_LINDEX);
            }
            Ok(())
        }
    }

    impl IDataObject_Impl for Remote_Impl {
        fn GetData(&self, format: *const FORMATETC) -> windows_core::Result<STGMEDIUM> {
            // SAFETY: the caller passes a valid FORMATETC.
            let format = unsafe { &*format };
            self.has(format)?;
            if format.cfFormat == self.descriptor_format {
                // SAFETY: a fresh movable block of the descriptor's size,
                // filled while locked; the caller frees it (no release unknown).
                let block = unsafe {
                    let block = GlobalAlloc(GMEM_MOVEABLE, self.descriptor.len());
                    let data = GlobalLock(block);
                    std::ptr::copy_nonoverlapping(self.descriptor.as_ptr(), data.cast::<u8>(), self.descriptor.len());
                    GlobalUnlock(block);
                    block
                };
                return Ok(STGMEDIUM {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    u: STGMEDIUM_0 { hGlobal: HGLOBAL(block) },
                    pUnkForRelease: ManuallyDrop::new(None),
                });
            }
            // SAFETY: copies the bytes into a stream of its own.
            let stream = unsafe { SHCreateMemStream(Some(&self.contents[format.lindex as usize])) }.ok_or(E_OUTOFMEMORY)?;
            Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(stream)) },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }

        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows_core::Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
            // SAFETY: the caller passes a valid FORMATETC.
            self.has(unsafe { &*format }).err().unwrap_or(S_OK)
        }

        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
            // SAFETY: the caller passes a FORMATETC to fill.
            unsafe { (*out).ptd = std::ptr::null_mut() };
            DATA_S_SAMEFORMATETC
        }

        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> windows_core::Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumFormatEtc(&self, direction: u32) -> windows_core::Result<IEnumFORMATETC> {
            if direction != DATADIR_GET.0 as u32 {
                return Err(E_NOTIMPL.into());
            }
            // SAFETY: the enumerator copies the formats.
            unsafe { SHCreateStdEnumFmtEtc(&self.formats()) }
        }

        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> windows_core::Result<u32> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }

        fn DUnadvise(&self, _: u32) -> windows_core::Result<()> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }

        fn EnumDAdvise(&self) -> windows_core::Result<IEnumSTATDATA> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("platzwart-paste-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn remote(descriptor: Vec<u8>, contents: Vec<Vec<u8>>) -> Remote {
        Remote {
            descriptor_format: registered_format(DESCRIPTOR).unwrap() as u16,
            contents_format: registered_format("FileContents").unwrap() as u16,
            descriptor,
            contents,
        }
    }

    fn paste(folder: &Path, remote: Remote) -> std::io::Result<bool> {
        let remote = std::sync::Mutex::new(Some(remote));
        let remote = move || remote.lock().unwrap().take().unwrap();
        on_ole_thread(folder.to_path_buf(), move |folder| {
            let data: IDataObject = remote().into();
            drop_into(&folder, &data, DROPEFFECT_COPY)
        })
    }

    /// Files copied on another computer land in the folder, with their
    /// content (fetched as streams), their folders and their dates.
    #[test]
    fn files_from_another_computer_are_pasted() {
        let folder = scratch("remote");
        let written = FD_ATTRIBUTES | FD_FILESIZE | FD_WRITESTIME;
        let names = group(&[
            descriptor(written, 0x20, NEW_YEAR_2020, 5, "notiz.txt"),
            descriptor(FD_ATTRIBUTES, 0x10, 0, 0, "Ordner"),
            descriptor(written, 0x20, NEW_YEAR_2020, 5, r"Ordner\innen.txt"),
        ]);
        let pasted = paste(&folder, remote(names, vec![b"hallo".to_vec(), Vec::new(), b"innen".to_vec()]));

        let read = |name: &str| std::fs::read(folder.join(name)).ok();
        let (note, inner) = (read("notiz.txt"), read(r"Ordner\innen.txt"));
        let modified = std::fs::metadata(folder.join("notiz.txt")).and_then(|m| m.modified()).ok();
        let _ = std::fs::remove_dir_all(&folder);
        assert!(pasted.unwrap(), "the folder took them");
        assert_eq!(note.as_deref(), Some(&b"hallo"[..]));
        assert_eq!(inner.as_deref(), Some(&b"innen"[..]));
        assert_eq!(modified, Some(UNIX_EPOCH + Duration::from_secs(NEW_YEAR_2020_UNIX)));
    }

    /// A data object without anything a folder takes: nothing happens.
    #[test]
    fn nothing_to_paste() {
        let folder = scratch("nothing");
        let pasted = paste(&folder, remote(Vec::new(), Vec::new()));
        let left = std::fs::read_dir(&folder).map(|entries| entries.count()).unwrap_or(99);
        let _ = std::fs::remove_dir_all(&folder);
        assert!(!pasted.unwrap());
        assert_eq!(left, 0);
    }
}
