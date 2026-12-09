//! The network on Linux, the way the desktops find and reach it: computers
//! that announce SMB over Zeroconf (Avahi, on the system bus), Windows PCs
//! as Windows finds them (WS-Discovery) and those with a share mounted
//! already; their shares as GVfs lists them (`gio list`), or `smbclient`; a
//! share read through GVfs's mount (`gio mount`, with the passwords the
//! desktop keeps, or as guest), whose files then lie below
//! `$XDG_RUNTIME_DIR/gvfs`.

use std::collections::HashSet;
use std::io::{self, Read as _, Write as _};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::{Login, smb, wsd};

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

/// The logins given in this session, by computer: GVfs asks for one for
/// each share it mounts, and is answered with these.
static LOGINS: Mutex<Vec<(String, Login)>> = Mutex::new(Vec::new());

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
    let name = server;
    let server = &reach(server);
    let list = || run(Command::new("gio").arg("list").arg(smb::server_uri(server)), LISTING);
    let gio = list();
    if let Ok(output) = &gio {
        if output.status.success() {
            return Ok(smb::gio_shares(&String::from_utf8_lossy(&output.stdout)));
        }
        // GVfs lists a computer that wants a login once it is mounted with
        // one: with this session's, else it says so.
        match gio_mount(&smb::server_uri(server), login_for(name).as_ref(), false) {
            Ok(Mount::Done) => {
                if let Ok(output) = list()
                    && output.status.success()
                {
                    return Ok(smb::gio_shares(&String::from_utf8_lossy(&output.stdout)));
                }
            }
            Ok(Mount::WantsLogin | Mount::Refused) => return Err(login_wanted(server)),
            Err(_) => {}
        }
    }
    let mut smbclient = Command::new("smbclient");
    smbclient.args(["-g", "-L"]).arg(format!("//{server}"));
    match login_for(name) {
        Some(login) => {
            smbclient.arg("-U").arg(&login.user).env("PASSWD", &login.password);
            if !login.domain.is_empty() {
                smbclient.arg("-W").arg(&login.domain);
            }
        }
        None => {
            smbclient.arg("-N");
        }
    }
    match run(&mut smbclient, LISTING) {
        Ok(output) if output.status.success() => Ok(smb::smbclient_shares(&String::from_utf8_lossy(&output.stdout))),
        Ok(output) if smb::smbclient_wants_login(&String::from_utf8_lossy(&[output.stdout.as_slice(), &output.stderr].concat())) => {
            Err(login_wanted(server))
        }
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
/// folder its files lie in: with the passwords the desktop keeps or this
/// session's login, else as guest – else a login is wanted.
pub(crate) fn mount_share(server: &str, share: &str) -> io::Result<PathBuf> {
    if let Some(path) = mounted(server, share) {
        return Ok(path);
    }
    let uri = smb::share_uri(&reach(server), share);
    let done = match gio_mount(&uri, login_for(server).as_ref(), false)? {
        Mount::Done => true,
        // As guest, where the share lets guests in.
        Mount::WantsLogin | Mount::Refused => matches!(gio_mount(&uri, None, true), Ok(Mount::Done)),
    };
    if !done {
        return Err(login_wanted(&uri));
    }
    folder_of(server, share, &uri)
}

/// Mounts the share (or the computer, for its list of shares) as `login`;
/// kept for this session's further mounts on the computer, and in the
/// keyring if wanted.
pub(crate) fn log_in(server: &str, share: Option<&str>, login: &Login) -> io::Result<Option<PathBuf>> {
    let host = reach(server);
    let uri = share.map_or_else(|| smb::server_uri(&host), |share| smb::share_uri(&host, share));
    match gio_mount(&uri, Some(login), false)? {
        Mount::Done => {}
        Mount::WantsLogin | Mount::Refused => {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{uri}: user name or password not taken")));
        }
    }
    if let Ok(mut logins) = LOGINS.lock() {
        logins.retain(|(name, _)| !name.eq_ignore_ascii_case(server));
        logins.push((server.to_string(), login.clone()));
    }
    if login.remember {
        // In: whether it is kept for next time does not stop this time.
        let _ = remember(&host, login);
    }
    share.map(|share| folder_of(server, share, &uri)).transpose()
}

/// The login given for `server` in this session.
fn login_for(server: &str) -> Option<Login> {
    LOGINS.lock().ok()?.iter().find(|(name, _)| name.eq_ignore_ascii_case(server)).map(|(_, login)| login.clone())
}

fn login_wanted(place: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, format!("{place} wants a user name and password"))
}

/// Keeps `login` for `host` in the keyring, as GVfs keeps its own.
fn remember(host: &str, login: &Login) -> io::Result<()> {
    let (label, attributes) = smb::keyring_item(host, login);
    futures_lite::future::block_on(async {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        keyring.create_item(&label, &attributes, login.password.as_str(), true).await
    })
    .map_err(|err: oo7::Error| io::Error::other(err.to_string()))
}

/// How `gio mount` went – when it did not fail otherwise.
enum Mount {
    Done,
    /// It asked for a login, none was given.
    WantsLogin,
    /// It asked again for the login given: not taken.
    Refused,
}

/// Mounts `uri` with `gio mount`, answering its questions with `login`
/// (none: it gives up when it asks) – or as guest. Its prompts are read, so
/// it speaks English here (`LC_ALL=C`).
fn gio_mount(uri: &str, login: Option<&Login>, anonymous: bool) -> io::Result<Mount> {
    let mut command = Command::new("gio");
    command.arg("mount");
    if anonymous {
        command.arg("--anonymous");
    }
    command.arg(uri).env("LC_ALL", "C").env_remove("LANGUAGE").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut input = child.stdin.take();
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(io::Error::other("gio mount: no output"));
    };
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::Builder::new().name("gio-mount".into()).spawn(move || {
        let mut buffer = [0; 1024];
        while let Ok(size @ 1..) = stdout.read(&mut buffer) {
            if tx.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    })?;
    let complaints = std::thread::Builder::new().name("gio-mount-errors".into()).spawn(move || {
        let mut said = Vec::new();
        let _ = stderr.read_to_end(&mut said);
        said
    })?;
    let mut answers = smb::Answers::new(login);
    let mut said = String::new();
    let until = Instant::now() + MOUNTING;
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(chunk) => {
                said.push_str(&String::from_utf8_lossy(&chunk));
                let Some(prompt) = smb::prompt(&said) else { continue };
                // Answered: not taken for a prompt again.
                said.push('\n');
                match (answers.answer(prompt), input.as_mut()) {
                    (Some(line), Some(stdin)) => {
                        let _ = writeln!(stdin, "{line}").and_then(|()| stdin.flush());
                    }
                    // No answer: it gives up at the end of its input.
                    _ => drop(input.take()),
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("gio did not answer in {} seconds", MOUNTING.as_secs())));
            }
        }
    }
    drop(input);
    let status = child.wait()?;
    let stderr = complaints.join().unwrap_or_default();
    if status.success() {
        Ok(Mount::Done)
    } else if answers.refused() {
        Ok(Mount::Refused)
    } else if answers.wanted() {
        Ok(Mount::WantsLogin)
    } else {
        Err(failure("gio", &Output { status, stdout: said.into_bytes(), stderr }))
    }
}

/// The folder GVfs shows `share` of `server` in, once mounted from `uri`.
fn folder_of(server: &str, share: &str, uri: &str) -> io::Result<PathBuf> {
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
pub(super) fn run(command: &mut Command, timeout: Duration) -> io::Result<Output> {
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
