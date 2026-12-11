//! The network on macOS as its programs print it: the shares `smbutil view`
//! lists, the SMB volumes `mount` lists (`//jan@nas.local/Daten on
//! /Volumes/Daten (smbfs, …)`), the address `smbutil` takes with a login.
//! Plain text in and out – the programs are the macOS backend's
//! (`macos/network.rs`) – so it is tested everywhere.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::PathBuf;

use crate::Login;
use crate::smb::escape;

/// The kinds of resource `smbutil view` names in its "Type" column.
const KINDS: [&str; 4] = ["Disk", "Pipe", "Printer", "Device"];

/// The shared folders in what `smbutil view` prints: the rows below the
/// line of dashes whose type is "Disk", the hidden ones (`C$`) left out.
///
/// ```text
/// Share                                           Type    Comments
/// -------------------------------
/// Daten                                           Disk
/// IPC$                                            Pipe    IPC Service (Samba)
///
/// 2 shares listed
/// ```
pub(crate) fn view_shares(output: &str) -> Vec<String> {
    let mut lines = output.lines();
    let Some(header) = lines.by_ref().find(|line| line.trim_start().starts_with("Share") && line.contains("Type")) else {
        return Vec::new();
    };
    let column = header.find("Type");
    lines
        .skip_while(|line| line.trim().chars().all(|c| c == '-') && !line.trim().is_empty())
        .take_while(|line| !line.trim().is_empty())
        .filter_map(|line| row(line, column))
        .filter(|(name, kind)| *kind == "Disk" && !name.ends_with('$'))
        .map(|(name, _)| name.to_string())
        .collect()
}

/// A row's name and type: where the header has its "Type" column if the
/// row fits it, else before the first type word after spaces.
fn row(line: &str, column: Option<usize>) -> Option<(&str, &str)> {
    let at_column = column.filter(|&at| at > 0 && line.is_char_boundary(at) && line[..at].ends_with(' ') && !line[at..].starts_with(' '));
    let at = at_column.or_else(|| {
        KINDS
            .iter()
            .filter_map(|kind| {
                line.match_indices(kind).map(|(at, _)| at).find(|&at| {
                    at > 0 && line[..at].ends_with(' ') && line[at + kind.len()..].chars().next().is_none_or(char::is_whitespace)
                })
            })
            .min()
    })?;
    let name = line[..at].trim();
    let kind = line[at..].split_whitespace().next()?;
    (!name.is_empty()).then_some((name, kind))
}

/// The SMB volumes in what `mount` prints: computer, share and where its
/// files lie.
pub(crate) fn smb_mounts(mount_output: &str) -> Vec<(String, String, PathBuf)> {
    mount_output
        .lines()
        .filter_map(|line| {
            let (source, rest) = line.split_once(" on ")?;
            let open = rest.rfind(" (")?;
            let (point, options) = (&rest[..open], &rest[open + 2..]);
            if !options.starts_with("smbfs") {
                return None;
            }
            let address = source.strip_prefix("//")?;
            let (place, share) = address.split_once('/')?;
            let host = place.rsplit_once('@').map_or(place, |(_, host)| host);
            let share = unescape(share.trim_end_matches('/'));
            (!host.is_empty() && !share.is_empty()).then(|| (host.to_string(), share, PathBuf::from(point)))
        })
        .collect()
}

/// `%XX` turned back where it is whole; the rest as it is.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        let hex = (bytes[ix] == b'%').then(|| text.get(ix + 1..ix + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                ix += 3;
            }
            None => {
                out.push(bytes[ix]);
                ix += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The address `smbutil view` takes: `//server`, with a login
/// `//DOMAIN;user:password@server` (escaped).
pub(crate) fn view_address(server: &str, login: Option<&Login>) -> String {
    match login {
        None => format!("//{server}"),
        Some(login) => {
            let domain = if login.domain.is_empty() { String::new() } else { format!("{};", escape_strictly(&login.domain)) };
            format!("//{domain}{}:{}@{server}", escape_strictly(&login.user), escape_strictly(&login.password))
        }
    }
}

/// `text` with only letters, digits and `-._~` kept, the rest `%XX`: in
/// the user name and password of an address `@`, `:` and `;` have meaning.
fn escape_strictly(text: &str) -> String {
    text.bytes().map(|byte| if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) { char::from(byte).to_string() } else { format!("%{byte:02X}") }).collect()
}

/// The address the system mounts a share at: `smb://server/share`; with a
/// login `smb://DOMAIN;user@server/share` (the password apart).
pub(crate) fn share_address(server: &str, share: &str, login: Option<&Login>) -> String {
    let user = match login {
        None => String::new(),
        Some(login) if login.domain.is_empty() => format!("{}@", escape_strictly(&login.user)),
        Some(login) => format!("{};{}@", escape_strictly(&login.domain), escape_strictly(&login.user)),
    };
    format!("smb://{user}{}/{}", escape(server), escape(share))
}

/// What `NetFSMountURLSync` answered, as an error: 0 is none; cancelled in
/// the system's dialog (`userCanceledErr`, `ECANCELED`) is
/// [`std::io::ErrorKind::Interrupted`]; name or password not taken – or
/// wanted – is [`std::io::ErrorKind::PermissionDenied`]; an errno as it
/// is.
pub(crate) fn mount_error(status: i32) -> Option<std::io::Error> {
    use std::io::{Error, ErrorKind};
    /// `userCanceledErr`, `ECANCELED`.
    const CANCELLED: [i32; 2] = [-128, 89];
    /// `EPERM`, `EACCES`, `EAUTH`, `ENEEDAUTH`; NetFS's password to be
    /// changed, password policy, account restricted; NetAuth's internal
    /// error (what a wrong password gives).
    const LOGIN: [i32; 8] = [1, 13, 80, 81, -5045, -5046, -5999, -6600];
    match status {
        0 => None,
        status if CANCELLED.contains(&status) => Some(Error::new(ErrorKind::Interrupted, "cancelled")),
        status if LOGIN.contains(&status) => Some(Error::new(ErrorKind::PermissionDenied, format!("the share wants a login ({status})"))),
        status if status > 0 => Some(Error::from_raw_os_error(status)),
        status => Some(Error::other(format!("the share could not be mounted ({status})"))),
    }
}

/// Whether what `smbutil` wrote says the computer wants a login (or
/// another one).
pub(crate) fn wants_login(output: &str) -> bool {
    let text = output.to_lowercase();
    ["authentication", "permission denied", "logon failure", "access denied", "password"].iter().any(|said| text.contains(said))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// The folders, not the pipes and printers, not the hidden ones; a
    /// name with spaces whole; one too long for the column still found.
    #[test]
    fn shares_smbutil_lists() {
        let output = "Share                                           Type    Comments\n\
                      -------------------------------\n\
                      Daten                                           Disk    \n\
                      IPC$                                            Pipe    IPC Service (Samba 4.19)\n\
                      Fotos der Familie                               Disk    Bilder\n\
                      C$                                              Disk    Default share\n\
                      Laserdrucker                                    Printer HP\n\
                      Ein sehr langer Name, länger als die Spalte breit Disk    \n\
                      \n\
                      6 shares listed\n";
        assert_eq!(view_shares(output), ["Daten", "Fotos der Familie", "Ein sehr langer Name, länger als die Spalte breit"]);
        assert!(view_shares("").is_empty());
        assert!(view_shares("smbutil: server connection failed: Authentication error\n").is_empty());
    }

    /// SMB volumes only; the user before the computer left out, the share
    /// unescaped, a mount point with spaces whole.
    #[test]
    fn volumes_mount_lists() {
        let output = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                      //jan@nas.local/Daten on /Volumes/Daten (smbfs, nodev, nosuid, mounted by jan)\n\
                      //GUEST:@BUERO-PC/Fotos%20der%20Familie on /Volumes/Fotos der Familie (smbfs, nodev, nosuid, mounted by jan)\n\
                      afp_0TQ8Gm0QrXj40Lfo3l1ZqWQ1-1.2c000005 on /Volumes/Alt (afpfs, nodev, nosuid, mounted by jan)\n";
        assert_eq!(
            smb_mounts(output),
            [
                ("nas.local".to_string(), "Daten".to_string(), PathBuf::from("/Volumes/Daten")),
                ("BUERO-PC".to_string(), "Fotos der Familie".to_string(), PathBuf::from("/Volumes/Fotos der Familie")),
            ]
        );
    }

    /// The login in the address escaped, the domain before it.
    #[test]
    fn addresses() {
        assert_eq!(view_address("nas.local", None), "//nas.local");
        let login = Login::typed(r"BUERO\jan", "p@ss word", false);
        assert_eq!(view_address("nas.local", Some(&login)), "//BUERO;jan:p%40ss%20word@nas.local");
        assert_eq!(share_address("nas.local", "Fotos der Familie", None), "smb://nas.local/Fotos%20der%20Familie");
        assert_eq!(share_address("nas.local", "Daten", Some(&login)), "smb://BUERO;jan@nas.local/Daten");
        let plain = Login::typed("jan@büro", "x", false);
        assert_eq!(share_address("nas.local", "Daten", Some(&plain)), "smb://jan%40b%C3%BCro@nas.local/Daten");
        assert_eq!(unescape("a%2"), "a%2");
    }

    /// Cancelled apart from a login refused; an errno as it is.
    #[test]
    fn mounts_cancelled_or_refused() {
        use std::io::ErrorKind;
        assert!(mount_error(0).is_none());
        assert_eq!(mount_error(-128).map(|e| e.kind()), Some(ErrorKind::Interrupted));
        assert_eq!(mount_error(89).map(|e| e.kind()), Some(ErrorKind::Interrupted));
        assert_eq!(mount_error(80).map(|e| e.kind()), Some(ErrorKind::PermissionDenied));
        assert_eq!(mount_error(-6600).map(|e| e.kind()), Some(ErrorKind::PermissionDenied));
        assert_eq!(mount_error(2).and_then(|e| e.raw_os_error()), Some(2));
        assert_eq!(mount_error(-6602).map(|e| e.kind()), Some(ErrorKind::Other));
    }

    #[test]
    fn what_wants_a_login() {
        assert!(wants_login("smbutil: server connection failed: Authentication error"));
        assert!(wants_login("smbutil: server rejected the connection: Permission denied"));
        assert!(!wants_login("smbutil: server connection failed: No route to host"));
    }
}
