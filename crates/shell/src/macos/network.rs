//! The network on macOS, the way the Finder finds and reaches it: computers
//! that announce SMB over Bonjour, Windows PCs as Windows finds them
//! (WS-Discovery) and those with a share mounted already; their shares as
//! `smbutil view` lists them; a share mounted by the system (NetFS, as
//! "Connect to Server": its own login dialog where one is wanted, the
//! passwords of the keychain), whose files then lie in `/Volumes`.

use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use crate::{Login, smbfs, wsd};

/// How long Bonjour is listened to for computers.
const SEARCH: Duration = Duration::from_secs(3);
/// How long WS-Discovery waits for answers.
const PROBING: Duration = Duration::from_secs(2);
/// How long a computer may take to list its shares.
const LISTING: Duration = Duration::from_secs(30);

/// The Windows PCs found, by name (`BUERO-PC`), and their addresses: their
/// names are not always resolved, so they are reached at those.
static ADDRESSES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The logins given in this session, by computer.
static LOGINS: Mutex<Vec<(String, Login)>> = Mutex::new(Vec::new());

/// `\\host` for each computer found: those announcing SMB (Bonjour), the
/// Windows PCs (WS-Discovery), and those with a share mounted.
pub(crate) fn network_entries() -> io::Result<Vec<String>> {
    let windows = std::thread::Builder::new()
        .name("ws-discovery".into())
        .spawn(|| wsd::computers(Ipv4Addr::UNSPECIFIED, wsd::MULTICAST, PROBING))?;
    let mut hosts: Vec<String> = mounted_shares().into_iter().map(|(server, _, _)| named(&server)).collect();
    hosts.extend(super::bonjour::smb_hosts(SEARCH));
    // Without a network (no route for multicast), none.
    let windows = windows.join().ok().and_then(Result::ok).unwrap_or_default();
    if let Ok(mut addresses) = ADDRESSES.lock() {
        for pc in &windows {
            if let Some(host) = &pc.host {
                addresses.retain(|(name, _)| !name.eq_ignore_ascii_case(&pc.name));
                addresses.push((pc.name.clone(), host.clone()));
            }
        }
    }
    // A Samba server or a Mac announces itself both ways: once, by its
    // host name.
    let stem = |host: &str| host.strip_suffix(".local").unwrap_or(host).to_lowercase();
    let announced: std::collections::HashSet<String> = hosts.iter().map(|host| stem(host)).collect();
    hosts.extend(windows.into_iter().map(|pc| pc.name).filter(|name| !announced.contains(&stem(name))));
    let mut seen = std::collections::HashSet::new();
    Ok(hosts.into_iter().filter(|host| seen.insert(host.to_lowercase())).map(|host| format!(r"\\{host}")).collect())
}

/// Where `server` is reached: the address of a Windows PC found by that
/// name, else the name.
fn reach(server: &str) -> String {
    ADDRESSES
        .lock()
        .ok()
        .and_then(|addresses| addresses.iter().find(|(name, _)| name.eq_ignore_ascii_case(server)).map(|(_, host)| host.clone()))
        .unwrap_or_else(|| server.to_string())
}

/// The name of the Windows PC at the address `server`, else `server`.
fn named(server: &str) -> String {
    ADDRESSES
        .lock()
        .ok()
        .and_then(|addresses| addresses.iter().find(|(_, host)| host.eq_ignore_ascii_case(server)).map(|(name, _)| name.clone()))
        .unwrap_or_else(|| server.to_string())
}

/// The shares of `server`: with this session's login for it, else with
/// what the keychain has (Kerberos too), else as guest – else a login is
/// wanted.
pub(crate) fn network_shares(server: &str) -> io::Result<Vec<String>> {
    let host = reach(server);
    let login = login_for(server);
    match view(&host, login.as_ref(), false) {
        Err(err) if login.is_none() && crate::wants_login(&err) => view(&host, None, true),
        listed => listed,
    }
}

/// `smbutil view` of `host`, never asking for a password; `guest`: as
/// guest only.
fn view(host: &str, login: Option<&Login>, guest: bool) -> io::Result<Vec<String>> {
    let mut command = Command::new("/usr/bin/smbutil");
    command.arg("view").arg("-N");
    if guest {
        command.arg("-g");
    }
    // A login's password stands in the address: smbutil takes it nowhere
    // else (seen only by this user's processes and root).
    let output = run(command.arg(smbfs::view_address(host, login)), LISTING)?;
    let said = String::from_utf8_lossy(&[output.stdout.as_slice(), &output.stderr].concat()).into_owned();
    if output.status.success() {
        return Ok(smbfs::view_shares(&String::from_utf8_lossy(&output.stdout)));
    }
    if smbfs::wants_login(&said) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{host}: a login is wanted")));
    }
    let said = said.trim();
    Err(io::Error::other(if said.is_empty() { format!("smbutil: {}", output.status) } else { said.to_string() }))
}

/// Where the files of `share` lie: where it is mounted already, else the
/// system mounts it (with this session's login, else as the Finder does:
/// the keychain, its login dialog).
pub(crate) fn mount_share(server: &str, share: &str) -> io::Result<PathBuf> {
    if let Some(path) = mounted(server, share) {
        return Ok(path);
    }
    let host = reach(server);
    let points = super::netfs::mount(&host, share, login_for(server).as_ref())?;
    found(server, share, points)
}

/// Where the share just mounted lies: where NetFS said, else where `mount`
/// lists it.
fn found(server: &str, share: &str, points: Vec<PathBuf>) -> io::Result<PathBuf> {
    points
        .into_iter()
        .find(|point| point.is_dir())
        .or_else(|| mounted(server, share))
        .ok_or_else(|| io::Error::other(format!("{share} on {server} was mounted, but is not to be found")))
}

/// The share mounted as `login` (or, without a share, the computer's list
/// of shares read so); kept for this session's further shares of the
/// computer, and in the keychain if wanted – where the Finder finds it.
pub(crate) fn log_in(server: &str, share: Option<&str>, login: &Login) -> io::Result<Option<PathBuf>> {
    let host = reach(server);
    let found = match share {
        Some(share) => {
            let points = super::netfs::mount(&host, share, Some(login))?;
            Some(found(server, share, points)?)
        }
        None => {
            view(&host, Some(login), false)?;
            None
        }
    };
    if let Ok(mut logins) = LOGINS.lock() {
        logins.retain(|(name, _)| !name.eq_ignore_ascii_case(server));
        logins.push((server.to_string(), login.clone()));
    }
    if login.remember {
        // In: whether it is kept for next time does not stop this time.
        let _ = remember(&host, login);
    }
    Ok(found)
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecKeychainAddInternetPassword(
        keychain: *mut std::ffi::c_void,
        server_length: u32,
        server: *const u8,
        domain_length: u32,
        domain: *const u8,
        account_length: u32,
        account: *const u8,
        path_length: u32,
        path: *const u8,
        port: u16,
        protocol: u32,
        authentication: u32,
        password_length: u32,
        password: *const u8,
        item: *mut *mut std::ffi::c_void,
    ) -> i32;
}

/// `kSecProtocolTypeSMB` and `kSecAuthenticationTypeDefault`: four
/// characters each.
const PROTOCOL_SMB: u32 = u32::from_be_bytes(*b"smb ");
const AUTHENTICATION_DEFAULT: u32 = u32::from_be_bytes(*b"dflt");
/// `errSecDuplicateItem`: kept already.
const DUPLICATE: i32 = -25299;

/// Keeps `login` for `host` in the default keychain, as the system's login
/// dialog keeps SMB passwords.
fn remember(host: &str, login: &Login) -> io::Result<()> {
    let length = |text: &str| u32::try_from(text.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too long"));
    // SAFETY: each pointer with its length, read during the call only; the
    // default keychain (null) and no item wanted back (null).
    let status = unsafe {
        SecKeychainAddInternetPassword(
            std::ptr::null_mut(),
            length(host)?,
            host.as_ptr(),
            length(&login.domain)?,
            login.domain.as_ptr(),
            length(&login.user)?,
            login.user.as_ptr(),
            0,
            std::ptr::null(),
            0,
            PROTOCOL_SMB,
            AUTHENTICATION_DEFAULT,
            length(&login.password)?,
            login.password.as_ptr(),
            std::ptr::null_mut(),
        )
    };
    match status {
        0 | DUPLICATE => Ok(()),
        status => Err(io::Error::other(format!("the keychain did not keep the password ({status})"))),
    }
}

/// The login given for `server` in this session.
fn login_for(server: &str) -> Option<Login> {
    LOGINS.lock().ok()?.iter().find(|(name, _)| name.eq_ignore_ascii_case(server)).map(|(_, login)| login.clone())
}

/// Where `share` of `server` (by its name or address) is mounted.
fn mounted(server: &str, share: &str) -> Option<PathBuf> {
    let host = reach(server);
    let stem = |host: &str| host.strip_suffix(".local").unwrap_or(host).to_lowercase();
    mounted_shares()
        .into_iter()
        .find(|(on, mounted_share, _)| (stem(on) == stem(server) || stem(on) == stem(&host)) && mounted_share.eq_ignore_ascii_case(share))
        .map(|(_, _, path)| path)
}

/// The SMB volumes mounted: computer, share, where.
fn mounted_shares() -> Vec<(String, String, PathBuf)> {
    match run(&mut Command::new("/sbin/mount"), Duration::from_secs(10)) {
        Ok(output) if output.status.success() => smbfs::smb_mounts(&String::from_utf8_lossy(&output.stdout)),
        _ => Vec::new(),
    }
}

/// Runs `program` without input, at most `timeout` long (then it is
/// killed), and returns what it printed.
fn run(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    let program = command.get_program().to_string_lossy().into_owned();
    let child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name(program.clone()).spawn(move || {
        let _ = tx.send(child.wait_with_output());
    })?;
    match rx.recv_timeout(timeout) {
        Ok(output) => output,
        Err(_) => {
            if let Ok(pid) = libc::pid_t::try_from(pid) {
                // SAFETY: a plain system call on the child's process id; the
                // child is not waited for yet (that would have answered), so
                // the id is still its own.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            Err(io::Error::new(io::ErrorKind::TimedOut, format!("{program} did not answer in {} seconds", timeout.as_secs())))
        }
    }
}
