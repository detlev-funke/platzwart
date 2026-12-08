//! A connection to a host: SSH (russh); files over SFTP – or, for hosts
//! without it, over shell commands and `scp`; searching with `find` and
//! sizes with `du` on the host itself, like the FISH protocol does.
//!
//! The calls block (they run on a small tokio runtime of their own): call
//! them from a background thread.

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use russh::client::{self, Handle};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::profile::{Profile, Protocol};

#[cfg(any(test, feature = "test-server"))]
pub(crate) fn runtime_for_tests() -> &'static tokio::runtime::Runtime {
    runtime()
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ssh")
            .enable_all()
            .build()
            .expect("tokio runtime")
    });
    &RUNTIME
}

/// Why a call to the host failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The host is not known yet: its key's fingerprint, to be confirmed
    /// (then connect again with [`Credentials::trust_new_host`]).
    UnknownHost(String),
    /// The host's key is not the one recorded – maybe someone in between.
    HostKeyChanged(String),
    /// No way in was accepted: a password is needed (or another key).
    AuthFailed,
    /// The key file needs its passphrase.
    NeedsPassphrase(PathBuf),
    /// Anything else, as the library or the host put it.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnknownHost(fingerprint) => write!(f, "unknown host key {fingerprint}"),
            Error::HostKeyChanged(fingerprint) => write!(f, "the host key changed ({fingerprint})"),
            Error::AuthFailed => write!(f, "authentication failed"),
            Error::NeedsPassphrase(path) => write!(f, "{} needs its passphrase", path.display()),
            Error::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Error {}

fn other(err: impl fmt::Display) -> Error {
    Error::Other(err.to_string())
}

/// What the user gave for this connection.
#[derive(Debug, Clone, Default)]
pub struct Credentials {
    /// The login's password; `None`: the agent, then the key files.
    pub password: Option<String>,
    /// For an encrypted key file.
    pub passphrase: Option<String>,
    /// The user confirmed the unknown host's key: record it.
    pub trust_new_host: bool,
    /// Leave the SSH agent out (tests).
    pub skip_agent: bool,
}

/// A file or folder on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The name, without the path.
    pub name: String,
    /// Its full path on the host.
    pub path: String,
    /// A folder, not a file.
    pub is_dir: bool,
    /// Size in bytes.
    pub size: u64,
    /// Seconds since 1970; 0 if unknown.
    pub modified: i64,
}

/// What the host's key check found.
#[derive(Default)]
struct KeyCheck {
    fingerprint: String,
    unknown: bool,
    changed: bool,
    /// `known_hosts` could not be read for this host.
    unreadable: Option<String>,
}

struct Client {
    host: String,
    port: u16,
    known_hosts: PathBuf,
    /// The keys `known_hosts` has for this host (of any kind).
    known: Result<Vec<keys::PublicKey>, String>,
    trust_new: bool,
    check: Arc<Mutex<KeyCheck>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else { return Ok(false) };
        let mut check = self.check.lock().unwrap_or_else(|e| e.into_inner());
        check.fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        match &self.known {
            Err(err) => {
                check.unreadable = Some(err.clone());
                Ok(false)
            }
            Ok(known) if known.iter().any(|k| k.key_data() == key.key_data()) => Ok(true),
            // Another key is recorded – of the same kind or not: a host
            // that no longer shows the key it had is not a new host.
            Ok(known) if !known.is_empty() => {
                check.changed = true;
                Ok(false)
            }
            Ok(_) if self.trust_new => {
                if let Some(dir) = self.known_hosts.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = keys::known_hosts::learn_known_hosts_path(&self.host, self.port, key, &self.known_hosts);
                Ok(true)
            }
            Ok(_) => {
                check.unknown = true;
                Ok(false)
            }
        }
    }
}

/// The host key kinds to ask for: those of the keys known for the host
/// first (as OpenSSH does), so a host with several keys shows the one on
/// record.
fn host_key_order(known: &[keys::PublicKey]) -> Vec<keys::Algorithm> {
    let rsa = |algorithm: &keys::Algorithm| matches!(algorithm, keys::Algorithm::Rsa { .. });
    let fits = |algorithm: &keys::Algorithm| known.iter().any(|k| if rsa(algorithm) { rsa(&k.algorithm()) } else { k.algorithm() == *algorithm });
    let all = russh::Preferred::DEFAULT.key;
    all.iter().filter(|a| fits(a)).chain(all.iter().filter(|a| !fits(a))).cloned().collect()
}

/// A connected, logged-in host.
pub struct Session {
    handle: Handle<Client>,
    sftp: Option<SftpSession>,
    profile: Profile,
}

impl Session {
    /// Connects and logs in: with the password if given, else the agent,
    /// then the profile's key file (or `~/.ssh/id_*`). Host keys are checked
    /// against `known_hosts`.
    pub fn connect(profile: &Profile, credentials: &Credentials, known_hosts: &Path) -> Result<Session, Error> {
        runtime().block_on(connect(profile.clone(), credentials.clone(), known_hosts.to_path_buf()))
    }

    /// The profile it connected with.
    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// The folder to start in: the profile's, else the login's home.
    pub fn start_dir(&self) -> Result<String, Error> {
        if let Some(dir) = self.profile.start_dir.clone().filter(|d| !d.is_empty()) {
            return Ok(dir);
        }
        match &self.sftp {
            Some(sftp) => runtime().block_on(sftp.canonicalize(".")).map(|p| p.to_string()).map_err(other),
            None => self.exec("pwd").map(|(_, out, _)| out.trim().to_string()),
        }
    }

    /// The entries of `dir` (without `.` and `..`).
    pub fn list(&self, dir: &str) -> Result<Vec<Entry>, Error> {
        let Some(sftp) = &self.sftp else { return self.list_with_shell(dir) };
        runtime().block_on(async {
            let mut entries = Vec::new();
            for item in sftp.read_dir(dir).await.map_err(other)? {
                let name = item.file_name().to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let meta = item.metadata();
                entries.push(Entry {
                    path: join(dir, &name),
                    name,
                    is_dir: meta.is_dir(),
                    size: if meta.is_dir() { 0 } else { meta.len() },
                    modified: meta.mtime.map_or(0, i64::from),
                });
            }
            Ok(entries)
        })
    }

    /// Lists with `find` (GNU), for hosts without SFTP.
    fn list_with_shell(&self, dir: &str) -> Result<Vec<Entry>, Error> {
        let command = format!("find {} -mindepth 1 -maxdepth 1 -printf {FIND_FORMAT}", quote(dir));
        let (status, out, err) = self.exec(&command)?;
        if status != 0 && out.is_empty() {
            return Err(Error::Other(err.trim().to_string()));
        }
        Ok(parse_find(&out).into_iter().filter(|e| below(dir, &e.path).is_some_and(|rest| !rest.contains('/'))).collect())
    }

    /// Runs `command` in the host's shell: exit status, output, errors.
    pub fn exec(&self, command: &str) -> Result<(u32, String, String), Error> {
        runtime().block_on(async {
            let mut channel = self.handle.channel_open_session().await.map_err(other)?;
            channel.exec(true, command).await.map_err(other)?;
            let (mut out, mut err, mut status) = (Vec::new(), Vec::new(), 0);
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { data } => out.extend_from_slice(&data),
                    ChannelMsg::ExtendedData { data, ext: 1 } => err.extend_from_slice(&data),
                    ChannelMsg::ExitStatus { exit_status } => status = exit_status,
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            Ok((status, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned()))
        })
    }

    /// Files (and folders) below `dir` whose name matches `pattern` (`*`
    /// and `?` allowed; without them, names containing it), found by
    /// `find` on the host – nothing is transferred to search.
    pub fn search(&self, dir: &str, pattern: &str, limit: usize) -> Result<Vec<Entry>, Error> {
        let pattern = if pattern.contains(['*', '?']) { pattern.to_string() } else { format!("*{pattern}*") };
        let command = format!("find {} -mindepth 1 -iname {} -printf {FIND_FORMAT} 2>/dev/null | head -z -n {limit}", quote(dir), quote(&pattern));
        let (_, out, _) = self.exec(&command)?;
        Ok(parse_find(&out).into_iter().filter(|e| below(dir, &e.path).is_some()).collect())
    }

    /// The size of everything below `dir` (`du` on the host), in bytes.
    pub fn size_of(&self, dir: &str) -> Result<u64, Error> {
        let (_, out, err) = self.exec(&format!("du -sk {} 2>/dev/null", quote(dir)))?;
        out.split_whitespace()
            .next()
            .and_then(|kib| kib.parse::<u64>().ok())
            .map(|kib| kib * 1024)
            .ok_or_else(|| Error::Other(err.trim().to_string()))
    }

    /// Copies the file `remote` to `local` (not replacing one there);
    /// `progress` gets the bytes so far. Returns the bytes copied.
    pub fn download(&self, remote: &str, local: &Path, progress: &(dyn Fn(u64) + Sync)) -> Result<u64, Error> {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(local).map_err(other)?;
        let result = match &self.sftp {
            Some(sftp) => runtime().block_on(async {
                let mut source = sftp.open(remote).await.map_err(other)?;
                copy_from(&mut source, &mut file, progress).await
            }),
            None => self.scp_download(remote, &mut file, progress),
        };
        if result.is_err() {
            drop(file);
            let _ = std::fs::remove_file(local);
        }
        result
    }

    /// Copies the local file to `remote` (a new file there).
    pub fn upload(&self, local: &Path, remote: &str, progress: &(dyn Fn(u64) + Sync)) -> Result<u64, Error> {
        let mut file = std::fs::File::open(local).map_err(other)?;
        match &self.sftp {
            Some(sftp) => runtime().block_on(async {
                if sftp.try_exists(remote).await.unwrap_or(false) {
                    return Err(Error::Other(format!("{remote} exists already")));
                }
                // EXCLUDE: still not one that came in the meantime.
                let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
                let mut target = sftp.open_with_flags(remote, flags).await.map_err(other)?;
                let mut buffer = vec![0u8; 64 * 1024];
                let mut done = 0u64;
                loop {
                    let n = std::io::Read::read(&mut file, &mut buffer).map_err(other)?;
                    if n == 0 {
                        break;
                    }
                    target.write_all(&buffer[..n]).await.map_err(other)?;
                    done += n as u64;
                    progress(done);
                }
                target.shutdown().await.map_err(other)?;
                Ok(done)
            }),
            None => self.scp_upload(&mut file, remote, progress),
        }
    }

    /// Creates the folder `path`; its parent must exist.
    pub fn make_dir(&self, path: &str) -> Result<(), Error> {
        match &self.sftp {
            Some(sftp) => runtime().block_on(sftp.create_dir(path)).map_err(other),
            None => self.shell_ok(&format!("mkdir -- {}", quote(path))),
        }
    }

    /// Renames or moves `from` to `to`.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), Error> {
        match &self.sftp {
            Some(sftp) => runtime().block_on(sftp.rename(from, to)).map_err(other),
            None => self.shell_ok(&format!("mv -n -- {} {}", quote(from), quote(to))),
        }
    }

    /// Removes the folder `path` only while it is empty (`rmdir`): what was
    /// put into it meanwhile stays, and so does the folder.
    pub fn remove_empty_dir(&self, path: &str) -> Result<(), Error> {
        match &self.sftp {
            Some(sftp) => runtime().block_on(sftp.remove_dir(path)).map_err(other),
            None => self.shell_ok(&format!("rmdir -- {}", quote(path))),
        }
    }

    /// Deletes a file, or a folder with everything in it.
    pub fn remove(&self, path: &str, is_dir: bool) -> Result<(), Error> {
        match (&self.sftp, is_dir) {
            (Some(sftp), false) => runtime().block_on(sftp.remove_file(path)).map_err(other),
            (Some(sftp), true) => {
                for entry in self.list(path)? {
                    self.remove(&entry.path, entry.is_dir)?;
                }
                runtime().block_on(sftp.remove_dir(path)).map_err(other)
            }
            (None, _) => self.shell_ok(&format!("rm -rf -- {}", quote(path))),
        }
    }

    fn shell_ok(&self, command: &str) -> Result<(), Error> {
        let (status, _, err) = self.exec(command)?;
        if status == 0 { Ok(()) } else { Err(Error::Other(err.trim().to_string())) }
    }

    /// `scp -f`: the host sends the file.
    fn scp_download(&self, remote: &str, file: &mut std::fs::File, progress: &(dyn Fn(u64) + Sync)) -> Result<u64, Error> {
        runtime().block_on(async {
            let channel = self.handle.channel_open_session().await.map_err(other)?;
            channel.exec(true, format!("scp -f -- {}", quote(remote))).await.map_err(other)?;
            let mut stream = channel.into_stream();
            stream.write_all(&[0]).await.map_err(other)?;
            let header = read_line(&mut stream).await?;
            let size: u64 = header
                .strip_prefix('C')
                .and_then(|h| h.split(' ').nth(1))
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| Error::Other(header.trim_start_matches(['\u{1}', '\u{2}']).trim().to_string()))?;
            stream.write_all(&[0]).await.map_err(other)?;
            let mut buffer = vec![0u8; 64 * 1024];
            let mut done = 0u64;
            while done < size {
                let want = buffer.len().min((size - done) as usize);
                let n = stream.read(&mut buffer[..want]).await.map_err(other)?;
                if n == 0 {
                    return Err(Error::Other("the connection ended early".into()));
                }
                file.write_all(&buffer[..n]).map_err(other)?;
                done += n as u64;
                progress(done);
            }
            let mut status = [0u8; 1];
            stream.read_exact(&mut status).await.map_err(other)?;
            stream.write_all(&[0]).await.map_err(other)?;
            Ok(done)
        })
    }

    /// `scp -t`: the host takes the file – a new one: scp itself would
    /// replace one there, so the host is asked first.
    fn scp_upload(&self, file: &mut std::fs::File, remote: &str, progress: &(dyn Fn(u64) + Sync)) -> Result<u64, Error> {
        let size = file.metadata().map_err(other)?.len();
        let (dir, name) = remote.rsplit_once('/').unwrap_or((".", remote));
        if name.is_empty() || name.contains('\n') {
            return Err(Error::Other(format!("{remote}: not a name scp can send")));
        }
        // 0: there; 1: not there; anything else: unknown – no upload.
        match self.exec(&format!("test -e {0} || test -L {0}", quote(remote)))? {
            (0, ..) => return Err(Error::Other(format!("{remote} exists already"))),
            (1, ..) => {}
            (_, _, err) => return Err(Error::Other(format!("{remote}: {}", err.trim()))),
        }
        runtime().block_on(async {
            let channel = self.handle.channel_open_session().await.map_err(other)?;
            channel.exec(true, format!("scp -t -- {}", quote(if dir.is_empty() { "/" } else { dir }))).await.map_err(other)?;
            let mut stream = channel.into_stream();
            expect_ok(&mut stream).await?;
            stream.write_all(format!("C0644 {size} {name}\n").as_bytes()).await.map_err(other)?;
            expect_ok(&mut stream).await?;
            let mut buffer = vec![0u8; 64 * 1024];
            let mut done = 0u64;
            loop {
                let n = std::io::Read::read(file, &mut buffer).map_err(other)?;
                if n == 0 {
                    break;
                }
                stream.write_all(&buffer[..n]).await.map_err(other)?;
                done += n as u64;
                progress(done);
            }
            stream.write_all(&[0]).await.map_err(other)?;
            expect_ok(&mut stream).await?;
            Ok(done)
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let handle = &self.handle;
        let _ = runtime().block_on(handle.disconnect(Disconnect::ByApplication, "", "en"));
    }
}

async fn connect(profile: Profile, credentials: Credentials, known_hosts: PathBuf) -> Result<Session, Error> {
    let known = keys::known_hosts::known_host_keys_path(&profile.host, profile.port, &known_hosts)
        .map(|found| found.into_iter().map(|(_, key)| key).collect::<Vec<_>>())
        .map_err(|err| format!("{}: {err}", known_hosts.display()));
    let preferred = russh::Preferred { key: host_key_order(known.as_deref().unwrap_or_default()).into(), ..Default::default() };
    let config = Arc::new(client::Config { inactivity_timeout: None, preferred, ..Default::default() });
    let check = Arc::new(Mutex::new(KeyCheck::default()));
    let client = Client {
        host: profile.host.clone(),
        port: profile.port,
        known_hosts,
        known,
        trust_new: credentials.trust_new_host,
        check: check.clone(),
    };
    let connected = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        client::connect(config, (profile.host.as_str(), profile.port), client),
    )
    .await
    .map_err(|_| Error::Other(format!("{} does not answer", profile.address())))?;
    let mut handle = match connected {
        Ok(handle) => handle,
        Err(err) => {
            let check = check.lock().unwrap_or_else(|e| e.into_inner());
            return Err(if let Some(unreadable) = &check.unreadable {
                Error::Other(unreadable.clone())
            } else if check.changed {
                Error::HostKeyChanged(check.fingerprint.clone())
            } else if check.unknown {
                Error::UnknownHost(check.fingerprint.clone())
            } else {
                other(err)
            });
        }
    };
    login(&mut handle, &profile, &credentials).await?;
    let sftp = match profile.protocol {
        Protocol::Sftp => {
            let channel = handle.channel_open_session().await.map_err(other)?;
            channel.request_subsystem(true, "sftp").await.map_err(other)?;
            Some(SftpSession::new(channel.into_stream()).await.map_err(other)?)
        }
        Protocol::Scp => None,
    };
    Ok(Session { handle, sftp, profile })
}

async fn login(handle: &mut Handle<Client>, profile: &Profile, credentials: &Credentials) -> Result<(), Error> {
    let user = if profile.user.is_empty() { std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default() } else { profile.user.clone() };
    if let Some(password) = &credentials.password {
        let result = handle.authenticate_password(&user, password).await.map_err(other)?;
        return if result.success() { Ok(()) } else { Err(Error::AuthFailed) };
    }
    // The agent first (OpenSSH's on Windows, SSH_AUTH_SOCK elsewhere).
    if let Some(mut agent) = if credentials.skip_agent { None } else { agent().await } {
        let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
        for identity in agent.request_identities().await.unwrap_or_default() {
            let key = identity.public_key().into_owned();
            if let Ok(result) = handle.authenticate_publickey_with(&user, key, hash, &mut agent).await
                && result.success()
            {
                return Ok(());
            }
        }
    }
    // Then key files.
    let home = home();
    let files: Vec<PathBuf> = match &profile.key_file {
        Some(file) => vec![file.clone()],
        None => ["id_ed25519", "id_ecdsa", "id_rsa"].iter().map(|name| home.join(".ssh").join(name)).filter(|p| p.is_file()).collect(),
    };
    for file in files {
        let key = match keys::load_secret_key(&file, credentials.passphrase.as_deref()) {
            Ok(key) => key,
            Err(_) if credentials.passphrase.is_none() && is_encrypted(&file) => return Err(Error::NeedsPassphrase(file)),
            Err(_) => continue,
        };
        let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
        let result = handle.authenticate_publickey(&user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await.map_err(other)?;
        if result.success() {
            return Ok(());
        }
    }
    Err(Error::AuthFailed)
}

#[cfg(windows)]
async fn agent() -> Option<keys::agent::client::AgentClient<impl keys::agent::client::AgentStream>> {
    keys::agent::client::AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await.ok()
}

#[cfg(not(windows))]
async fn agent() -> Option<keys::agent::client::AgentClient<impl keys::agent::client::AgentStream>> {
    keys::agent::client::AgentClient::connect_env().await.ok()
}

fn is_encrypted(file: &Path) -> bool {
    std::fs::read_to_string(file).is_ok_and(|text| text.contains("ENCRYPTED") || keys::decode_secret_key(&text, None).is_err())
}

fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// `~/.ssh/known_hosts`, as OpenSSH keeps it.
pub fn known_hosts_file() -> PathBuf {
    home().join(".ssh").join("known_hosts")
}

async fn copy_from(
    source: &mut (impl tokio::io::AsyncRead + Unpin),
    file: &mut std::fs::File,
    progress: &(dyn Fn(u64) + Sync),
) -> Result<u64, Error> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = source.read(&mut buffer).await.map_err(other)?;
        if n == 0 {
            return Ok(done);
        }
        file.write_all(&buffer[..n]).map_err(other)?;
        done += n as u64;
        progress(done);
    }
}

async fn read_line(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> Result<String, Error> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte).await.map_err(other)?;
        if byte[0] == b'\n' {
            return Ok(String::from_utf8_lossy(&line).into_owned());
        }
        line.push(byte[0]);
    }
}

/// One status byte of the scp protocol: 0 is fine, else a message follows.
async fn expect_ok(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> Result<(), Error> {
    let mut status = [0u8; 1];
    stream.read_exact(&mut status).await.map_err(other)?;
    if status[0] == 0 {
        return Ok(());
    }
    Err(Error::Other(read_line(stream).await.unwrap_or_default()))
}

/// `a/b` from folder and name.
pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

/// The folder above (`/` stays `/`).
pub fn parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((dir, _)) => dir.into(),
    }
}

/// `text` as one shell word: in single quotes, `'` as `'\''`.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// What `find` prints of each entry: kind, size, time, path – ended by NUL,
/// the one byte a path cannot hold (a name may hold line breaks and tabs).
const FIND_FORMAT: &str = r"'%y\t%s\t%T@\t%p\0'";

/// The rest of `path` below the folder `dir`, if it lies below it.
fn below<'a>(dir: &str, path: &'a str) -> Option<&'a str> {
    path.strip_prefix(dir.trim_end_matches('/'))?.strip_prefix('/').filter(|rest| !rest.is_empty())
}

/// The entries `find -printf` printed in [`FIND_FORMAT`].
fn parse_find(output: &str) -> Vec<Entry> {
    output
        .split('\0')
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            let (kind, size, time, path) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
            let path = path.trim_end_matches('/').to_string();
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            let is_dir = kind == "d";
            Some(Entry {
                name,
                is_dir,
                size: if is_dir { 0 } else { size.parse().unwrap_or(0) },
                modified: time.split('.').next().and_then(|t| t.parse().ok()).unwrap_or(0),
                path,
            })
        })
        .collect()
}

#[cfg(test)]
mod server_tests {
    use super::{Credentials, Error, Session};
    use crate::profile::{Profile, Protocol};
    use crate::test_server::{self, CLIENT_KEY, HOST_KEY, OTHER_HOST_KEY, PASSWORD, USER};

    fn credentials(password: Option<&str>, trust: bool) -> Credentials {
        Credentials { password: password.map(Into::into), passphrase: None, trust_new_host: trust, skip_agent: true }
    }

    /// Against an SSH server in the test process: the unknown host is asked
    /// about, then remembered (in a known_hosts of the test's own); a wrong
    /// password fails; browsing, transfers, renaming, deleting and the
    /// search with `find` work; a key file logs in too.
    #[test]
    fn sessions_against_a_local_server() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("server");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/a.txt"), "Hallo").unwrap();
        let port = test_server::start(root.clone());
        let known = test_server::known_hosts(dir.path());
        let mut profile = Profile::new("Test", "127.0.0.1", USER);
        profile.port = port;

        match Session::connect(&profile, &credentials(Some(PASSWORD), false), &known) {
            Err(Error::UnknownHost(fingerprint)) => assert_eq!(fingerprint, test_server::host_fingerprint()),
            Err(other) => panic!("{other}"),
            Ok(_) => panic!("an unknown host was let in"),
        }
        assert_eq!(Session::connect(&profile, &credentials(Some("falsch"), true), &known).err(), Some(Error::AuthFailed));
        // Trusted before: known now.
        let session = Session::connect(&profile, &credentials(Some(PASSWORD), false), &known).unwrap();
        assert_eq!(session.start_dir().unwrap(), "/");
        let top = session.list("/").unwrap();
        assert!(top.iter().any(|e| e.name == "docs" && e.is_dir && e.path == "/docs"), "{top:?}");
        let docs = session.list("/docs").unwrap();
        assert_eq!(docs.iter().map(|e| (e.name.as_str(), e.size)).collect::<Vec<_>>(), [("a.txt", 5)]);

        let local = dir.path().join("a.txt");
        let seen = std::sync::Mutex::new(0u64);
        assert_eq!(session.download("/docs/a.txt", &local, &|n| *seen.lock().unwrap() = n).unwrap(), 5);
        assert_eq!((std::fs::read_to_string(&local).unwrap(), *seen.lock().unwrap()), ("Hallo".to_string(), 5));
        assert!(session.download("/docs/a.txt", &local, &|_| {}).is_err(), "an existing file is not replaced");

        let upload = dir.path().join("neu.txt");
        std::fs::write(&upload, vec![b'x'; 200_000]).unwrap();
        assert_eq!(session.upload(&upload, "/docs/neu.txt", &|_| {}).unwrap(), 200_000);
        assert_eq!(std::fs::read(root.join("docs/neu.txt")).unwrap().len(), 200_000);
        assert!(session.upload(&upload, "/docs/neu.txt", &|_| {}).is_err(), "an existing file is not replaced");
        session.rename("/docs/neu.txt", "/docs/umbenannt.txt").unwrap();
        session.make_dir("/docs/unter").unwrap();
        assert!(root.join("docs/umbenannt.txt").is_file() && root.join("docs/unter").is_dir());
        // Only while empty: a folder with something in it stays.
        std::fs::write(root.join("docs/unter/drin.txt"), "x").unwrap();
        assert!(session.remove_empty_dir("/docs/unter").is_err());
        assert!(root.join("docs/unter/drin.txt").is_file());
        session.make_dir("/docs/leer").unwrap();
        session.remove_empty_dir("/docs/leer").unwrap();
        assert!(!root.join("docs/leer").exists());
        session.remove("/docs", true).unwrap();
        assert!(!root.join("docs").exists());

        // A line break in a name makes no entry of its own (no `/home`
        // to delete); what is not below the folder is left out.
        let found = session.search("/projekte", "bericht", 100).unwrap();
        let paths: Vec<&str> = found.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["/projekte/bericht-final.pdf", "/projekte/berichte", "/projekte/x\nd\t0\t0\t/home"]);
        assert_eq!((found[0].name.as_str(), found[0].size, found[1].is_dir, found[2].name.as_str()), ("bericht-final.pdf", 1234, true, "home"));
        drop(session);

        let key = dir.path().join("test_key");
        std::fs::write(&key, CLIENT_KEY).unwrap();
        profile.key_file = Some(key);
        let by_key = Session::connect(&profile, &credentials(None, false), &known).unwrap();
        assert!(by_key.list("/").is_ok());
    }

    /// A host without SFTP: listed with `find` (nothing made up by a line
    /// break in a name), files sent with `scp` – which would replace a file
    /// there, so one there is refused; folders made with `mkdir`, taken
    /// away with `rmdir` (only while empty).
    #[test]
    fn scp_and_find_on_a_host_without_sftp() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("server");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let mut profile = Profile::new("Test", "127.0.0.1", USER);
        profile.port = test_server::start(root.clone());
        profile.protocol = Protocol::Scp;
        let known = test_server::known_hosts(dir.path());
        std::fs::write(&known, test_server::known_hosts_line(profile.port)).unwrap();
        let session = Session::connect(&profile, &credentials(Some(PASSWORD), false), &known).unwrap();

        let listed = session.list("/projekte").unwrap();
        assert_eq!(listed.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["/projekte/bericht-final.pdf", "/projekte/berichte"]);

        let upload = dir.path().join("neu.txt");
        std::fs::write(&upload, "erste").unwrap();
        for name in ["neu.txt", "it's.txt"] {
            let remote = format!("/docs/{name}");
            assert_eq!(session.upload(&upload, &remote, &|_| {}).unwrap(), 5, "{name}");
        }
        std::fs::write(&upload, "zweite").unwrap();
        for name in ["neu.txt", "it's.txt"] {
            let remote = format!("/docs/{name}");
            assert!(session.upload(&upload, &remote, &|_| {}).is_err(), "{name}: an existing file is not replaced");
            assert_eq!(std::fs::read_to_string(root.join("docs").join(name)).unwrap(), "erste", "{name}");
        }

        // Folders with mkdir and rmdir – the latter only while empty.
        session.make_dir("/docs/neu").unwrap();
        assert!(root.join("docs/neu").is_dir());
        assert!(session.remove_empty_dir("/docs").is_err(), "not empty");
        assert!(root.join("docs/neu.txt").is_file());
        session.remove_empty_dir("/docs/neu").unwrap();
        assert!(!root.join("docs/neu").exists());
    }

    /// A host showing a key of another kind than the one on record has
    /// changed – it is no new host to learn; a host with keys of several
    /// kinds is asked for the one on record; an entry for the host that
    /// cannot be read lets nothing in (and nothing is learnt).
    #[test]
    fn host_keys_of_another_kind() {
        let dir = tempfile::tempdir().unwrap();
        let known = test_server::known_hosts(dir.path());
        let mut profile = Profile::new("Test", "127.0.0.1", USER);

        profile.port = test_server::start(dir.path().to_path_buf());
        let line = test_server::known_hosts_line_of(profile.port, OTHER_HOST_KEY);
        std::fs::write(&known, &line).unwrap();
        match Session::connect(&profile, &credentials(Some(PASSWORD), true), &known) {
            Err(Error::HostKeyChanged(fingerprint)) => assert_eq!(fingerprint, test_server::host_fingerprint()),
            Err(other) => panic!("{other}"),
            Ok(_) => panic!("a host showing another key was let in"),
        }
        assert_eq!(std::fs::read_to_string(&known).unwrap(), line, "nothing learnt");

        profile.port = test_server::start_with_keys(dir.path().to_path_buf(), &[HOST_KEY, OTHER_HOST_KEY]);
        std::fs::write(&known, test_server::known_hosts_line_of(profile.port, OTHER_HOST_KEY)).unwrap();
        if let Err(err) = Session::connect(&profile, &credentials(Some(PASSWORD), false), &known) {
            panic!("the key on record was not asked for: {err}");
        }

        let broken = format!("[127.0.0.1]:{} ssh-ed25519 kaputt\n", profile.port);
        std::fs::write(&known, &broken).unwrap();
        assert!(matches!(Session::connect(&profile, &credentials(Some(PASSWORD), true), &known), Err(Error::Other(_))));
        assert_eq!(std::fs::read_to_string(&known).unwrap(), broken, "nothing learnt");
    }
}

#[cfg(test)]
mod tests {
    use super::{below, host_key_order, join, parent, parse_find, quote};
    use russh::keys::{Algorithm, EcdsaCurve, HashAlg, parse_public_key_base64};

    #[test]
    fn shell_pieces() {
        assert_eq!(quote("it's here"), r"'it'\''s here'");
        assert_eq!((join("/home/a", "b"), join("/", "b")), ("/home/a/b".to_string(), "/b".to_string()));
        assert_eq!((parent("/home/a/b"), parent("/home"), parent("/")), ("/home/a".to_string(), "/".to_string(), "/".to_string()));
        // A line break in a name stays in the name.
        let found = parse_find("d\t4096\t1700000000.5\t/srv/daten\0f\t1234\t1700000001.0\t/srv/daten/no\nf\t0\t0\t/etc\0");
        assert_eq!(found.len(), 2);
        assert!(found[0].is_dir && found[0].size == 0 && found[0].name == "daten");
        assert_eq!((found[1].path.as_str(), found[1].size, found[1].modified), ("/srv/daten/no\nf\t0\t0\t/etc", 1234, 1_700_000_001));
        assert_eq!((below("/srv", "/srv/a/b"), below("/srv/", "/srv/a"), below("/", "/a")), (Some("a/b"), Some("a"), Some("a")));
        assert_eq!((below("/srv", "/srvx/a"), below("/srv", "/srv"), below("/srv", "/etc")), (None, None, None));
    }

    /// The kinds of the keys on record are asked for first: all RSA
    /// signatures for an RSA key.
    #[test]
    fn host_keys_on_record_come_first() {
        assert_eq!(host_key_order(&[]), russh::Preferred::DEFAULT.key.to_vec());
        let rsa = parse_public_key_base64(RSA).unwrap();
        let ecdsa = Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 };
        let order = host_key_order(&[rsa]);
        let rsa_first = [Some(HashAlg::Sha512), Some(HashAlg::Sha256), None].map(|hash| Algorithm::Rsa { hash });
        assert_eq!(order[..3], rsa_first);
        assert_eq!((order[3].clone(), order[4].clone(), order.len()), (Algorithm::Ed25519, ecdsa, russh::Preferred::DEFAULT.key.len()));
    }

    /// A throwaway public key (its private half is gone).
    const RSA: &str = "AAAAB3NzaC1yc2EAAAADAQABAAABAQCt+uQGHTAWtwiR9q4hUmyrp8wz15zsPNRnfFtcs+PfaTlxycNLdikuHRL5Q83BtvR2qwzx3DvEHNnlS4zBeCRAYwV7BNKFanNe6/WAEa4IId+mKteBvYJcwR1J/2yK8/egbb/gYEQbWs4AqgOdY/qkpWrP+EU3PuAarGtIl5ROJbKGa41S8HqAZ1g4VsmETSPkNxViZNvUGDR3GBsJQ+uqEaI2tm8BsGVOuzFDNqWRO3buJODHQJsYEPPZbgfeBUsMCCwwNiOjKqRskVEFiivI6Ut7m96P2+/Khj0qjc9KQxcdfEFxUN3xI4eZFUazSPLbQodaFO+Jphdxvc3R4l3V";
}
