//! The network as Explorer shows it: the computers in its "Network" folder
//! (`FOLDERID_NetworkFolder`, which finds them like Explorer: WS-Discovery,
//! NetBIOS …) and the disk shares of a computer (`NetShareEnum`).

use std::io;
use std::os::windows::ffi::OsStrExt as _;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_NetworkFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT, SHGetKnownFolderItem,
    SIGDN_DESKTOPABSOLUTEPARSING,
};
use windows_sys::Win32::NetworkManagement::NetManagement::{MAX_PREFERRED_LENGTH, NetApiBufferFree};
use windows_sys::Win32::Storage::FileSystem::{NetShareEnum, SHARE_INFO_1, STYPE_DISKTREE, STYPE_SPECIAL};

use super::com;

const ERROR_MORE_DATA: u32 = 234;

/// Windows reads a share where it is: at its UNC path.
pub(crate) fn mount_share(server: &str, share: &str) -> io::Result<std::path::PathBuf> {
    Ok(std::path::PathBuf::from(format!(r"\\{server}\{share}")))
}

pub(crate) fn network_entries() -> io::Result<Vec<String>> {
    com::ensure_initialized();
    // SAFETY: plain COM calls on interfaces the calls hand out; each display
    // name is freed once, after it was copied.
    unsafe {
        let network: IShellItem = SHGetKnownFolderItem(&FOLDERID_NetworkFolder, KF_FLAG_DEFAULT, None).map_err(to_io)?;
        let items: IEnumShellItems = network.BindToHandler(None, &BHID_EnumItems).map_err(to_io)?;
        let mut names = Vec::new();
        loop {
            let mut slot = [None];
            let mut fetched = 0u32;
            if items.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = slot[0].take() else { break };
            if let Ok(name) = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) {
                if let Ok(text) = name.to_string() {
                    names.push(text);
                }
                CoTaskMemFree(Some(name.0 as *const _));
            }
        }
        Ok(names)
    }
}

pub(crate) fn network_shares(server: &str) -> io::Result<Vec<String>> {
    let server: Vec<u16> = std::ffi::OsStr::new(&format!(r"\\{server}")).encode_wide().chain([0]).collect();
    let mut buffer: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total) = (0u32, 0u32);
    // SAFETY: `server` is NUL-terminated; the out-pointers are valid. With
    // MAX_PREFERRED_LENGTH all entries come in one buffer, freed below.
    let result = unsafe {
        NetShareEnum(server.as_ptr(), 1, &mut buffer, MAX_PREFERRED_LENGTH, &mut read, &mut total, std::ptr::null_mut())
    };
    if result != 0 && result != ERROR_MORE_DATA {
        if !buffer.is_null() {
            // SAFETY: allocated by NetShareEnum.
            unsafe { NetApiBufferFree(buffer as *const _) };
        }
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let mut shares = Vec::new();
    if !buffer.is_null() {
        // SAFETY: on success the buffer holds `read` SHARE_INFO_1 records
        // whose strings are NUL-terminated and live in the same buffer.
        unsafe {
            let infos = std::slice::from_raw_parts(buffer as *const SHARE_INFO_1, read as usize);
            for info in infos {
                if info.shi1_netname.is_null() {
                    continue;
                }
                let len = (0..).take_while(|&i| *info.shi1_netname.add(i) != 0).count();
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(info.shi1_netname, len));
                if listed(&name, info.shi1_type) {
                    shares.push(name);
                }
            }
            NetApiBufferFree(buffer as *const _);
        }
    }
    Ok(shares)
}

/// Whether Explorer lists a share of this name and type: folders only (no
/// printers, no IPC), and not the hidden ones (`C$`, `ADMIN$`, `IPC$`).
fn listed(name: &str, kind: u32) -> bool {
    kind & 0xFF == STYPE_DISKTREE && kind & STYPE_SPECIAL == 0 && !name.ends_with('$')
}

fn to_io(error: windows::core::Error) -> io::Error {
    io::Error::other(error.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shared_folders_are_listed() {
        const PRINTER: u32 = 1;
        const IPC: u32 = 3;
        const TEMPORARY: u32 = 0x4000_0000;
        assert!(listed("Daten", STYPE_DISKTREE));
        assert!(listed("Upload", STYPE_DISKTREE | TEMPORARY));
        assert!(!listed("C$", STYPE_DISKTREE | STYPE_SPECIAL));
        assert!(!listed("IPC$", IPC | STYPE_SPECIAL));
        assert!(!listed("Laser", PRINTER));
        assert!(!listed("Versteckt$", STYPE_DISKTREE));
    }
}
