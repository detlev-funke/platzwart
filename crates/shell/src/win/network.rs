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
use windows_sys::Win32::NetworkManagement::WNet::{CONNECT_TEMPORARY, NETRESOURCEW, RESOURCETYPE_ANY, RESOURCETYPE_DISK, WNetAddConnection2W};
use windows_sys::Win32::Security::Credentials::{CRED_PERSIST_ENTERPRISE, CRED_TYPE_DOMAIN_PASSWORD, CREDENTIALW, CredWriteW};
use windows_sys::Win32::Storage::FileSystem::{NetShareEnum, SHARE_INFO_1, STYPE_DISKTREE, STYPE_SPECIAL};

use super::com;
use super::path::wide_nul;
use crate::Login;

const ERROR_MORE_DATA: u32 = 234;

/// Windows reads a share where it is, at its UNC path – once it lets the
/// user in (else an error that wants a login).
pub(crate) fn mount_share(server: &str, share: &str) -> io::Result<std::path::PathBuf> {
    let path = std::path::PathBuf::from(format!(r"\\{server}\{share}"));
    match std::fs::read_dir(&path) {
        Ok(_) => Ok(path),
        Err(err) => Err(err.raw_os_error().map_or(err, |code| network_error(code as u32))),
    }
}

/// Connects to `\\server\share` (or `\\server\IPC$`) as `login`, for this
/// session; remembered in the Credential Manager if wanted, as Explorer's
/// "Remember my credentials" does (for the computer, not the share).
pub(crate) fn log_in(server: &str, share: Option<&str>, login: &Login) -> io::Result<Option<std::path::PathBuf>> {
    let remote = format!(r"\\{server}\{}", share.unwrap_or("IPC$"));
    let wide = |text: &str| wide_nul(std::ffi::OsStr::new(text)).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput));
    let (mut remote_w, password, user) = (wide(&remote)?, wide(&login.password)?, wide(&login.qualified())?);
    let resource = NETRESOURCEW {
        dwType: if share.is_some() { RESOURCETYPE_DISK } else { RESOURCETYPE_ANY },
        lpRemoteName: remote_w.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: the strings are NUL-terminated and outlive the call; no local
    // device is named, so nothing but the connection is made.
    let result = unsafe { WNetAddConnection2W(&resource, password.as_ptr(), user.as_ptr(), CONNECT_TEMPORARY) };
    if result != 0 {
        return Err(network_error(result));
    }
    if login.remember {
        // In: whether it is kept for next time does not stop this time.
        let _ = remember(server, login);
    }
    Ok(share.map(|_| std::path::PathBuf::from(remote)))
}

/// Keeps `login` for `server` in the Credential Manager, where Windows
/// looks when it connects (as `cmdkey /add:server` does).
fn remember(server: &str, login: &Login) -> io::Result<()> {
    let wide = |text: &str| wide_nul(std::ffi::OsStr::new(text)).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput));
    let (mut target, mut user) = (wide(server)?, wide(&login.qualified())?);
    let mut secret: Vec<u8> = login.password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_DOMAIN_PASSWORD,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: secret.len() as u32,
        CredentialBlob: secret.as_mut_ptr(),
        Persist: CRED_PERSIST_ENTERPRISE,
        UserName: user.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: every pointer points into a buffer alive across the call.
    let written = unsafe { CredWriteW(&credential, 0) };
    secret.fill(0);
    if written == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The error of a network call: one another login could get past comes as
/// `PermissionDenied` (see `crate::wants_login`), with the system's words.
fn network_error(code: u32) -> io::Error {
    let error = io::Error::from_raw_os_error(code as i32);
    if wants_login(code) { io::Error::new(io::ErrorKind::PermissionDenied, error.to_string()) } else { error }
}

/// Whether the system's error `code` says: not with this login.
fn wants_login(code: u32) -> bool {
    matches!(
        code,
        5 // ERROR_ACCESS_DENIED
            | 86 // ERROR_INVALID_PASSWORD
            | 1244 // ERROR_NOT_AUTHENTICATED
            | 1326 // ERROR_LOGON_FAILURE
            | 1327 // ERROR_ACCOUNT_RESTRICTION (no password, say)
            | 1330 // ERROR_PASSWORD_EXPIRED
            | 1331 // ERROR_ACCOUNT_DISABLED
            | 1385 // ERROR_LOGON_TYPE_NOT_GRANTED
            | 1907 // ERROR_PASSWORD_MUST_CHANGE
            | 1909 // ERROR_ACCOUNT_LOCKED_OUT
            | 2202 // NERR_BadUsername
    )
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
        return Err(network_error(result));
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

    /// Wrong or missing login: a login dialog helps; a computer or share
    /// that is not there does not.
    #[test]
    fn errors_that_want_a_login() {
        for code in [5, 86, 1326, 1327, 1385] {
            assert!(crate::wants_login(&network_error(code)), "{code}");
            assert!(!network_error(code).to_string().is_empty());
        }
        for code in [53, 67, 64, 1219, 1231] {
            assert!(!crate::wants_login(&network_error(code)), "{code}");
            assert_eq!(network_error(code).raw_os_error(), Some(code as i32));
        }
    }
}
