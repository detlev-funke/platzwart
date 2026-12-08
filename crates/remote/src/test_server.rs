//! An SSH server inside the test process: password `geheim` for user
//! `test`, or the test key; SFTP over a temporary folder (its `/`); `find`
//! commands answered with a fixed listing, `test -e` and `scp -t` (taking
//! a file, replacing one there like scp does) on that folder, all else
//! refused. Nothing leaves the computer and no window appears.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use russh::keys::{PrivateKey, decode_secret_key};
use russh::server::{Auth, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, Status, StatusCode, Version};
use tokio::sync::Mutex;

/// The user the server lets in.
pub const USER: &str = "test";
/// That user's password.
pub const PASSWORD: &str = "geheim";
/// The private key the server lets in, besides the password.
pub const CLIENT_KEY: &str = include_str!("testdata/client_key");
const CLIENT_PUBLIC: &str = include_str!("testdata/client_key.pub");
/// The server's host key (Ed25519).
pub const HOST_KEY: &str = include_str!("testdata/host_key");
/// A host key of another kind (ECDSA), for [`start_with_keys`].
pub const OTHER_HOST_KEY: &str = include_str!("testdata/host_key_ecdsa");
/// What `find` "prints" on this server: a file and a folder in
/// `/projekte`, a folder below a folder whose name holds a line break
/// and what looks like an entry `/home`, a file elsewhere.
pub const FIND_OUTPUT: &str = "f\t1234\t1700000000.0\t/projekte/bericht-final.pdf\0\
    d\t0\t1700000100.0\t/projekte/berichte\0\
    d\t4096\t1700000200.0\t/projekte/x\nd\t0\t0\t/home\0\
    f\t7\t1700000300.0\t/anderswo/bericht.txt\0";

/// Starts the server on a free port of 127.0.0.1 and returns the port.
pub fn start(root: PathBuf) -> u16 {
    start_with_keys(root, &[HOST_KEY])
}

/// The server with these host keys (a client takes one of them).
pub fn start_with_keys(root: PathBuf, host_keys: &[&str]) -> u16 {
    let keys = host_keys.iter().map(|key| decode_secret_key(key, None).unwrap()).collect();
    super::session::runtime_for_tests().block_on(async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = Arc::new(russh::server::Config {
            auth_rejection_time: std::time::Duration::from_millis(10),
            auth_rejection_time_initial: Some(std::time::Duration::ZERO),
            keys,
            ..Default::default()
        });
        tokio::spawn(async move {
            let mut server = Server { root };
            let _ = server.run_on_socket(config, &listener).await;
        });
        port
    })
}

/// The host key's fingerprint, as a client sees it.
pub fn host_fingerprint() -> String {
    let key: PrivateKey = decode_secret_key(HOST_KEY, None).unwrap();
    key.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string()
}

#[derive(Clone)]
struct Server {
    root: PathBuf,
}

impl russh::server::Server for Server {
    type Handler = Connection;

    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Connection {
        Connection { root: self.root.clone(), channels: Arc::new(Mutex::new(HashMap::new())) }
    }
}

struct Connection {
    root: PathBuf,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl russh::server::Handler for Connection {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == USER && password == PASSWORD { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        let wanted = russh::keys::parse_public_key_base64(CLIENT_PUBLIC.split_whitespace().nth(1).unwrap()).unwrap();
        Ok(if user == USER && *key.public_key == wanted { Auth::Accept } else { Auth::reject() })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        let channel = self.channels.lock().await.remove(&id);
        match (name, channel) {
            ("sftp", Some(channel)) => {
                session.channel_success(id)?;
                let handler = Sftp { root: self.root.clone(), handles: HashMap::new(), next: 0 };
                tokio::spawn(russh_sftp::server::run(channel.into_stream(), handler));
            }
            _ => session.channel_failure(id)?,
        }
        Ok(())
    }

    async fn exec_request(&mut self, id: ChannelId, data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        session.channel_success(id)?;
        if let Some(dir) = command.strip_prefix("scp -t -- ").and_then(quoted)
            && let Some(channel) = self.channels.lock().await.remove(&id)
        {
            tokio::spawn(scp_sink(channel, self.root.join(dir.trim_start_matches('/'))));
            return Ok(());
        }
        let (output, status) = if command.starts_with("find ") {
            (FIND_OUTPUT, 0)
        } else if let Some(path) = command.strip_prefix("test -e ").and_then(quoted) {
            let path = self.root.join(path.trim_start_matches('/'));
            ("", if std::fs::symlink_metadata(path).is_ok() { 0 } else { 1 })
        } else if let Some(path) = command.strip_prefix("mkdir -- ").and_then(quoted) {
            ("", if std::fs::create_dir(self.root.join(path.trim_start_matches('/'))).is_ok() { 0 } else { 1 })
        } else if let Some(path) = command.strip_prefix("rmdir -- ").and_then(quoted) {
            // Like rmdir: only an empty folder.
            ("", if std::fs::remove_dir(self.root.join(path.trim_start_matches('/'))).is_ok() { 0 } else { 1 })
        } else {
            ("", 127)
        };
        session.data(id, output.as_bytes().to_vec())?;
        session.exit_status_request(id, status)?;
        session.eof(id)?;
        session.close(id)?;
        Ok(())
    }
}

/// The first word of `text`, in single quotes as the client writes it
/// (`'` as `'\''`), unquoted.
fn quoted(text: &str) -> Option<String> {
    let mut rest = text.strip_prefix('\'')?;
    let mut word = String::new();
    loop {
        let end = rest.find('\'')?;
        word.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        match rest.strip_prefix("\\''") {
            Some(more) => {
                word.push('\'');
                rest = more;
            }
            None => return Some(word),
        }
    }
}

/// `scp -t` into `dir`: one file, replacing one of its name there.
async fn scp_sink(channel: Channel<Msg>, dir: PathBuf) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = channel.into_stream();
    let _ = stream.write_all(&[0]).await;
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    while stream.read_exact(&mut byte).await.is_ok() && byte[0] != b'\n' {
        header.push(byte[0]);
    }
    // "C0644 <size> <name>"
    let header = String::from_utf8_lossy(&header).into_owned();
    let mut parts = header.splitn(3, ' ');
    let (Some(_), Some(Ok(size)), Some(name)) = (parts.next(), parts.next().map(str::parse::<usize>), parts.next()) else { return };
    let _ = stream.write_all(&[0]).await;
    let mut data = vec![0u8; size];
    if stream.read_exact(&mut data).await.is_err() || stream.read_exact(&mut byte).await.is_err() {
        return;
    }
    let reply: &[u8] = if std::fs::write(dir.join(name), &data).is_ok() { &[0] } else { b"\x01cannot write\n" };
    let _ = stream.write_all(reply).await;
    let _ = stream.shutdown().await;
}

enum Opened {
    File(std::fs::File),
    /// A folder: the entries are sent once.
    Dir(Option<Vec<File>>),
}

struct Sftp {
    root: PathBuf,
    handles: HashMap<String, Opened>,
    next: u64,
}

impl Sftp {
    fn local(&self, path: &str) -> PathBuf {
        let relative = path.trim_start_matches('/');
        if relative.is_empty() || relative == "." { self.root.clone() } else { self.root.join(relative) }
    }

    fn handle(&mut self, opened: Opened) -> String {
        self.next += 1;
        let key = format!("h{}", self.next);
        self.handles.insert(key.clone(), opened);
        key
    }

    fn ok(id: u32) -> Status {
        Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en".into() }
    }
}

fn failed(_: std::io::Error) -> StatusCode {
    StatusCode::Failure
}

fn key_of(handle: &SftpHandle) -> String {
    String::from_utf8_lossy(handle.as_bytes()).into_owned()
}

impl russh_sftp::server::Handler for Sftp {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: russh_sftp::protocol::SftpString) -> Result<Name, Self::Error> {
        let path = path.to_string();
        let real = if path == "." || path.is_empty() { "/".to_string() } else { path };
        Ok(Name { id, files: vec![File::dummy(real)] })
    }

    async fn opendir(&mut self, id: u32, path: russh_sftp::protocol::SftpString) -> Result<Handle, Self::Error> {
        let dir = self.local(&path.to_string());
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(|_| StatusCode::NoSuchFile)? {
            let entry = entry.map_err(failed)?;
            let meta = entry.metadata().map_err(failed)?;
            files.push(File::new(entry.file_name().to_string_lossy().into_owned(), FileAttributes::from(&meta)));
        }
        let key = self.handle(Opened::Dir(Some(files)));
        Ok(Handle { id, handle: key.into() })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        match self.handles.get_mut(&key_of(&handle)) {
            Some(Opened::Dir(files)) => files.take().map(|files| Name { id, files }).ok_or(StatusCode::Eof),
            _ => Err(StatusCode::Failure),
        }
    }

    async fn open(
        &mut self,
        id: u32,
        filename: russh_sftp::protocol::SftpString,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = self.local(&filename.to_string());
        let file = if flags.contains(OpenFlags::WRITE) {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(flags.contains(OpenFlags::CREATE)).truncate(flags.contains(OpenFlags::TRUNCATE));
            if flags.contains(OpenFlags::EXCLUDE) {
                options.create_new(true);
            }
            options.open(&path)
        } else {
            std::fs::File::open(&path)
        }
        .map_err(|_| StatusCode::NoSuchFile)?;
        let key = self.handle(Opened::File(file));
        Ok(Handle { id, handle: key.into() })
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, Self::Error> {
        use std::io::{Read as _, Seek as _};
        let Some(Opened::File(file)) = self.handles.get_mut(&key_of(&handle)) else { return Err(StatusCode::Failure) };
        file.seek(std::io::SeekFrom::Start(offset)).map_err(failed)?;
        let mut data = vec![0u8; len as usize];
        let n = file.read(&mut data).map_err(failed)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        data.truncate(n);
        Ok(Data { id, data })
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Result<Status, Self::Error> {
        use std::io::{Seek as _, Write as _};
        let Some(Opened::File(file)) = self.handles.get_mut(&key_of(&handle)) else { return Err(StatusCode::Failure) };
        file.seek(std::io::SeekFrom::Start(offset)).map_err(failed)?;
        file.write_all(&data).map_err(failed)?;
        Ok(Self::ok(id))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        self.handles.remove(&key_of(&handle));
        Ok(Self::ok(id))
    }

    async fn stat(&mut self, id: u32, path: russh_sftp::protocol::SftpString) -> Result<Attrs, Self::Error> {
        let meta = std::fs::metadata(self.local(&path.to_string())).map_err(|_| StatusCode::NoSuchFile)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&meta) })
    }

    async fn lstat(&mut self, id: u32, path: russh_sftp::protocol::SftpString) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn mkdir(&mut self, id: u32, path: russh_sftp::protocol::SftpString, _: FileAttributes) -> Result<Status, Self::Error> {
        std::fs::create_dir(self.local(&path.to_string())).map_err(failed)?;
        Ok(Self::ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: russh_sftp::protocol::SftpString) -> Result<Status, Self::Error> {
        std::fs::remove_dir(self.local(&path.to_string())).map_err(failed)?;
        Ok(Self::ok(id))
    }

    async fn remove(&mut self, id: u32, path: russh_sftp::protocol::SftpString) -> Result<Status, Self::Error> {
        std::fs::remove_file(self.local(&path.to_string())).map_err(failed)?;
        Ok(Self::ok(id))
    }

    async fn rename(
        &mut self,
        id: u32,
        from: russh_sftp::protocol::SftpString,
        to: russh_sftp::protocol::SftpString,
    ) -> Result<Status, Self::Error> {
        std::fs::rename(self.local(&from.to_string()), self.local(&to.to_string())).map_err(failed)?;
        Ok(Self::ok(id))
    }
}

/// A temporary `known_hosts` for the tests (never the user's).
pub fn known_hosts(dir: &Path) -> PathBuf {
    dir.join("known_hosts")
}

/// The `known_hosts` line that makes the server known at `port`.
pub fn known_hosts_line(port: u16) -> String {
    known_hosts_line_of(port, HOST_KEY)
}

/// The `known_hosts` line for the host key `key` at `port`.
pub fn known_hosts_line_of(port: u16, key: &str) -> String {
    let key: PrivateKey = decode_secret_key(key, None).unwrap();
    format!("[127.0.0.1]:{port} {}\n", key.public_key().to_openssh().unwrap())
}
