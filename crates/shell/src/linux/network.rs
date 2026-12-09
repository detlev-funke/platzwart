//! The network on Linux, the way the desktops find and reach it: computers
//! that announce SMB over Zeroconf (Avahi, on the system bus), Windows PCs
//! as Windows finds them (WS-Discovery) and those with a share mounted
//! already; their shares as GVfs lists them (`gio list`), or `smbclient`; a
//! share read through GVfs's mount (`gio mount`, with the passwords the
//! desktop keeps, or as guest), whose files then lie below
//! `$XDG_RUNTIME_DIR/gvfs`.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::{smb, wsd};

const AVAHI: &str = "org.freedesktop.Avahi";
const AVAHI_SERVER: &str = "org.freedesktop.Avahi.Server";
const AVAHI_BROWSER: &str = "org.freedesktop.Avahi.ServiceBrowser";
/// Avahi: any network interface, any protocol.
const ANY: i32 = -1;
/// How long Avahi is listened to for computers.
const SEARCH: Duration = Duration::from_secs(3);
/// How long a computer may take to list its shares.
const LISTING: Duration = Duration::from_secs(30);
/// How long a mount may take (a password asked for is not answered).
const MOUNTING: Duration = Duration::from_secs(60);
/// How long WS-Discovery waits for answers, and then for each name
/// (answers come within half a second).
const PROBING: Duration = Duration::from_secs(2);

/// The Windows PCs found, by name (`BUERO-PC`), and their addresses: their
/// names are not always resolved (NetBIOS, LLMNR), so they are reached at
/// those.
static ADDRESSES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// `\\host` for each computer found: those announcing SMB on the local
/// network (Avahi), the Windows PCs (WS-Discovery), and those whose shares
/// GVfs has mounted.
pub(crate) fn network_entries() -> io::Result<Vec<String>> {
    let windows = std::thread::Builder::new()
        .name("ws-discovery".into())
        .spawn(|| wsd::computers(Ipv4Addr::UNSPECIFIED, wsd::MULTICAST, PROBING))?;
    let mut hosts = mounted_shares().into_iter().map(|(server, _, _)| named(&server)).collect::<Vec<_>>();
    // Without Avahi (no daemon, no system bus), only those.
    hosts.extend(announced(SEARCH).unwrap_or_default());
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
    // A Samba server announces itself both ways: once, by its host name.
    let stem = |host: &str| host.strip_suffix(".local").unwrap_or(host).to_lowercase();
    let announced: HashSet<String> = hosts.iter().map(|host| stem(host)).collect();
    hosts.extend(windows.into_iter().map(|pc| pc.name).filter(|name| !announced.contains(&stem(name))));
    let mut seen = HashSet::new();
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

/// The shares of `server`: as GVfs lists them, else `smbclient` – as guest.
pub(crate) fn network_shares(server: &str) -> io::Result<Vec<String>> {
    let server = &reach(server);
    let gio = run("gio", [OsStr::new("list"), OsStr::new(&smb::server_uri(server))], LISTING);
    if let Ok(output) = &gio
        && output.status.success()
    {
        return Ok(smb::gio_shares(&String::from_utf8_lossy(&output.stdout)));
    }
    let target = format!("//{server}");
    match run("smbclient", ["-g", "-N", "-L", &target].map(OsStr::new), LISTING) {
        Ok(output) if output.status.success() => Ok(smb::smbclient_shares(&String::from_utf8_lossy(&output.stdout))),
        smbclient => Err(match gio {
            Ok(output) => failure("gio", &output),
            Err(err) if err.kind() == io::ErrorKind::NotFound => match smbclient {
                Ok(output) => failure("smbclient", &output),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    io::Error::new(io::ErrorKind::Unsupported, "neither gio (GVfs) nor smbclient is installed")
                }
                Err(err) => err,
            },
            Err(err) => err,
        }),
    }
}

/// Mounts `share` of `server` with GVfs (if it is not yet) and returns the
/// folder its files lie in.
pub(crate) fn mount_share(server: &str, share: &str) -> io::Result<PathBuf> {
    if let Some(path) = mounted(server, share) {
        return Ok(path);
    }
    let uri = smb::share_uri(&reach(server), share);
    let output = run("gio", [OsStr::new("mount"), OsStr::new(&uri)], MOUNTING)?;
    if !output.status.success() {
        // No password kept for it: as guest, where the share lets guests in.
        let guest = run("gio", [OsStr::new("mount"), OsStr::new("--anonymous"), OsStr::new(&uri)], MOUNTING)?;
        if !guest.status.success() {
            return Err(failure("gio", &output));
        }
    }
    // The folder comes at once – or a moment later.
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(path) = mounted(server, share) {
            return Ok(path);
        }
        if Instant::now() >= until {
            return Err(io::Error::other(format!("{uri} is mounted, but GVfs shows no folder for it (gvfsd-fuse not running?)")));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The folder GVfs shows `share` of `server` in, if it is mounted (by its
/// name, or at its address).
fn mounted(server: &str, share: &str) -> Option<PathBuf> {
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    let address = reach(server);
    mounted_shares()
        .into_iter()
        .find(|(s, sh, _)| (same(s, server) || same(s, &address)) && same(sh, share))
        .map(|(_, _, path)| path)
}

/// The SMB shares GVfs has mounted: computer, share, folder.
fn mounted_shares() -> Vec<(String, String, PathBuf)> {
    let Some(gvfs) = gvfs_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&gvfs) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let (server, share) = smb::gvfs_share(&entry.file_name().to_string_lossy())?;
            Some((server, share, entry.path()))
        })
        .collect()
}

fn gvfs_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|dir| dir.is_absolute()).map(|dir| dir.join("gvfs"))
}

/// The error a program's failure makes: what it said, else how it ended.
fn failure(program: &str, output: &Output) -> io::Error {
    let said = smb::complaint(&String::from_utf8_lossy(&output.stderr)).or_else(|| smb::complaint(&String::from_utf8_lossy(&output.stdout)));
    io::Error::other(said.unwrap_or_else(|| format!("{program}: {}", output.status)))
}

/// Runs `program` without input, at most `timeout` long (then it is
/// killed), and returns what it printed.
fn run<'a>(program: &str, args: impl IntoIterator<Item = &'a OsStr>, timeout: Duration) -> io::Result<Output> {
    let child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name(program.to_string()).spawn(move || {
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

/// The host names of the computers announcing SMB (`_smb._tcp`) on the
/// local network, as Avahi finds them within `wait`.
fn announced(wait: Duration) -> zbus::Result<Vec<String>> {
    let connection = zbus::blocking::Connection::system()?;
    // Listening first: the browser starts telling at once.
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(AVAHI_BROWSER)?.build();
    let messages = zbus::blocking::MessageIterator::for_match_rule(rule, &connection, Some(256))?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("avahi".into())
        .spawn(move || {
            // Ends when the connection is closed.
            for message in messages {
                let Ok(message) = message else { break };
                if tx.send(message).is_err() {
                    break;
                }
            }
        })
        .map_err(|err| zbus::Error::InputOutput(err.into()))?;
    let reply = connection.call_method(Some(AVAHI), "/", Some(AVAHI_SERVER), "ServiceBrowserNew", &(ANY, ANY, "_smb._tcp", "", 0u32))?;
    let browser: zbus::zvariant::OwnedObjectPath = reply.body().deserialize()?;
    let mut services: Vec<(i32, i32, String, String, String)> = Vec::new();
    let until = Instant::now() + wait;
    while let Ok(message) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        let header = message.header();
        if header.path().map(|path| path.as_str()) != Some(browser.as_str()) {
            continue;
        }
        match header.member().map(|member| member.as_str()) {
            Some("ItemNew") => {
                if let Ok((interface, protocol, name, kind, domain, _)) = message.body().deserialize::<(i32, i32, String, String, String, u32)>()
                {
                    services.push((interface, protocol, name, kind, domain));
                }
            }
            Some("AllForNow" | "Failure") => break,
            _ => {}
        }
    }
    // Each service once (it comes for each interface and protocol), by the
    // name of its computer.
    let mut seen = HashSet::new();
    let mut hosts = Vec::new();
    for (interface, protocol, name, kind, domain) in services {
        if !seen.insert(name.clone()) {
            continue;
        }
        let resolved = connection
            .call_method(Some(AVAHI), "/", Some(AVAHI_SERVER), "ResolveService", &(interface, protocol, &name, &kind, &domain, ANY, 0u32))
            .and_then(|reply| {
                reply.body().deserialize::<(i32, i32, String, String, String, String, i32, String, u16, Vec<Vec<u8>>, u32)>()
            });
        if let Ok(found) = resolved {
            hosts.push(found.5);
        }
    }
    let _ = connection.call_method(Some(AVAHI), browser.as_str(), Some(AVAHI_BROWSER), "Free", &());
    connection.close()?;
    Ok(hosts)
}
