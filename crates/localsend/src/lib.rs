//! LocalSend (protocol v2): sending files to devices nearby and receiving
//! from them, like the LocalSend app on phones and computers.
//!
//! A [`Node`] announces itself by UDP multicast (224.0.0.167:53317), hears
//! the others' announcements and answers them, and runs an HTTPS server
//! with a self-signed certificate (its SHA-256 is the node's fingerprint).
//! Sending asks the receiver first (`prepare-upload`), then uploads each
//! file it accepted; receiving reports the request as an [`Event`] and waits
//! for [`Node::answer`].
//!
//! The calls block (a tokio runtime of its own does the work); events come
//! over a channel.

#![warn(missing_docs)]

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::body::{Body, Frame, Incoming as IncomingBody, SizeHint};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncRead, AsyncWriteExt as _, ReadBuf};
use tokio::sync::oneshot;

/// LocalSend's port: for the multicast announcements and, by default, the server.
pub const PORT: u16 = 53317;
const MULTICAST: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
const VERSION: &str = "2.1";
/// How long a request waits for the user's answer.
const ANSWER_TIME: Duration = Duration::from_secs(120);
/// The most a request to this node's server (who it is, what it offers)
/// or another device's answer may hold; more is refused unread.
const MAX_MESSAGE: usize = 4 << 20;
/// Files accepted but no upload for this long, none running: the sender is
/// gone, and the next offer is asked about.
const STALE: Duration = if cfg!(test) { Duration::from_millis(500) } else { Duration::from_secs(60) };

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("localsend")
            .enable_all()
            .build()
            .expect("tokio runtime")
    });
    &RUNTIME
}

// ----------------------------------------------------------------------------
// What devices say about themselves

/// What a device says about itself, as LocalSend's JSON has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    /// The name it shows to others.
    pub alias: String,
    /// The protocol version (`2.1`).
    #[serde(default)]
    pub version: String,
    /// `Windows`, `macOS`, a phone's model …
    #[serde(default)]
    pub device_model: Option<String>,
    /// `mobile`, `desktop`, `web`, `headless` or `server`.
    #[serde(default)]
    pub device_type: Option<String>,
    /// Tells devices apart; over HTTPS the SHA-256 of its certificate.
    pub fingerprint: String,
    /// Where its server listens; `None`: [`PORT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// `https` or `http`; `None`: `https`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Its download API is on (files to fetch from it); this node's never is.
    #[serde(default)]
    pub download: bool,
    /// `true` in a multicast announcement, which the others answer; not kept for a found device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announce: Option<bool>,
}

/// A device found nearby.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// What it says about itself.
    pub info: DeviceInfo,
    /// Where it was heard from.
    pub ip: IpAddr,
}

impl Device {
    /// Where its server listens: the port it gave, else [`PORT`].
    pub fn port(&self) -> u16 {
        self.info.port.unwrap_or(PORT)
    }

    fn https(&self) -> bool {
        self.info.protocol.as_deref() != Some("http")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileMeta {
    id: String,
    file_name: String,
    size: u64,
    file_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PrepareRequest {
    info: DeviceInfo,
    files: HashMap<String, FileMeta>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrepareResponse {
    session_id: String,
    files: HashMap<String, String>,
}

// ----------------------------------------------------------------------------
// The certificate

/// The node's certificate and key (PEM); kept, so its fingerprint stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The self-signed certificate, PEM.
    pub cert_pem: String,
    /// Its private key, PEM.
    pub key_pem: String,
}

impl Identity {
    /// A new self-signed certificate and key; keep it, so the fingerprint stays.
    pub fn generate() -> io::Result<Identity> {
        let made = rcgen::generate_simple_self_signed(vec!["localsend".to_string()]).map_err(io::Error::other)?;
        Ok(Identity { cert_pem: made.cert.pem(), key_pem: made.key_pair.serialize_pem() })
    }

    fn cert_der(&self) -> io::Result<Vec<u8>> {
        pem_body(&self.cert_pem, "CERTIFICATE")
    }

    /// The SHA-256 of the certificate, as LocalSend writes it.
    pub fn fingerprint(&self) -> io::Result<String> {
        Ok(hex(&Sha256::digest(self.cert_der()?)))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The DER bytes of the first `label` block of a PEM text.
fn pem_body(pem: &str, label: &str) -> io::Result<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no PEM block"))? + begin.len();
    let stop = pem[start..].find(&end).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PEM block not closed"))? + start;
    base64_decode(&pem[start..stop]).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad base64"))
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let digits: Vec<u8> = text.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').map(value).collect::<Option<_>>()?;
    let mut out = Vec::with_capacity(digits.len() * 3 / 4);
    for chunk in digits.chunks(4) {
        let n = chunk.iter().fold(0u32, |n, &d| (n << 6) | u32::from(d)) << (6 * (4 - chunk.len()));
        let bytes = n.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

// ----------------------------------------------------------------------------
// Events

/// A device that wants to send files here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// Pass it to [`Node::answer`].
    pub id: u64,
    /// The device that offers them.
    pub from: DeviceInfo,
    /// Names and sizes.
    pub files: Vec<(String, u64)>,
}

/// What a [`Node`] reports over [`Node::events`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A device was found (or announced itself again).
    Device(Device),
    /// Files are offered: answer with [`Node::answer`].
    Offer(Offer),
    /// A file arrived.
    /// `path`: where it was saved; `size`: in bytes.
    #[allow(missing_docs)]
    Received { path: PathBuf, size: u64 },
    /// All files of an offer arrived (or the sender stopped).
    /// `files`: how many arrived.
    #[allow(missing_docs)]
    Finished { files: usize },
}

/// Why a call to another device failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The receiver said no.
    Declined,
    /// The receiver is busy with another transfer.
    Busy,
    /// Anything else; the text says what.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Declined => f.write_str("declined"),
            Error::Busy => f.write_str("busy with another transfer"),
            Error::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Error {}

fn other(err: impl std::fmt::Display) -> Error {
    Error::Other(err.to_string())
}

// ----------------------------------------------------------------------------
// The node

/// How a [`Node`] starts: its name, certificate, address and download folder.
#[derive(Debug, Clone)]
pub struct Config {
    /// The name others see.
    pub alias: String,
    /// The certificate; keep it, so the fingerprint stays.
    pub identity: Identity,
    /// Where the server listens: all interfaces, or 127.0.0.1 in tests.
    pub bind: IpAddr,
    /// 53317; 0 picks a free port (tests).
    pub port: u16,
    /// Announce and listen by multicast (off in tests).
    pub multicast: bool,
    /// Where received files go.
    pub download_dir: PathBuf,
}

struct Receiving {
    id: String,
    /// File id → (name, size, token) of the files not yet received; an
    /// upload takes its file out, so each id is good for one upload.
    files: HashMap<String, (String, u64, String)>,
    /// How many files were accepted, and how many of them arrived.
    total: usize,
    done: usize,
    /// Uploads running, and since when none has (see [`STALE`]).
    active: usize,
    idle_since: std::time::Instant,
}

struct Shared {
    config: Config,
    info: DeviceInfo,
    devices: Mutex<HashMap<String, Device>>,
    answers: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    receiving: Mutex<Option<Receiving>>,
    events: async_channel::Sender<Event>,
    client: Arc<rustls::ClientConfig>,
    next: AtomicU64,
}

impl Shared {
    fn emit(&self, event: Event) {
        let _ = self.events.try_send(event);
    }

    fn found(&self, info: DeviceInfo, ip: IpAddr) -> Option<Device> {
        if info.fingerprint == self.info.fingerprint {
            return None;
        }
        let device = Device { info: DeviceInfo { announce: None, ..info }, ip };
        let mut devices = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        if devices.get(&device.info.fingerprint) != Some(&device) {
            devices.insert(device.info.fingerprint.clone(), device.clone());
            drop(devices);
            self.emit(Event::Device(device.clone()));
        }
        Some(device)
    }

    fn token(&self) -> String {
        let mut bytes = [0u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            let n = self.next.fetch_add(1, Ordering::Relaxed);
            bytes[..8].copy_from_slice(&n.to_le_bytes());
        }
        hex(&bytes)
    }
}

/// A running LocalSend node: its server, and multicast if asked for.
pub struct Node {
    shared: Arc<Shared>,
    events: async_channel::Receiver<Event>,
    port: u16,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Node {
    /// Starts the node: binds the server, listens by multicast (if
    /// [`Config::multicast`]) and announces itself. Blocks only until the
    /// server listens; the work runs on the crate's own tokio runtime until
    /// the node is dropped.
    pub fn start(config: Config) -> io::Result<Node> {
        let fingerprint = config.identity.fingerprint()?;
        let server = server_config(&config.identity)?;
        let (sender, events) = async_channel::unbounded();
        let mut info = DeviceInfo {
            alias: config.alias.clone(),
            version: VERSION.into(),
            device_model: Some(if cfg!(windows) { "Windows" } else if cfg!(target_os = "macos") { "macOS" } else { "Linux" }.into()),
            device_type: Some("desktop".into()),
            fingerprint,
            port: Some(config.port),
            protocol: Some("https".into()),
            download: false,
            announce: None,
        };
        let listener = runtime().block_on(tokio::net::TcpListener::bind(SocketAddr::new(config.bind, config.port)))?;
        let port = listener.local_addr()?.port();
        info.port = Some(port);
        let shared = Arc::new(Shared {
            info,
            devices: Mutex::new(HashMap::new()),
            answers: Mutex::new(HashMap::new()),
            receiving: Mutex::new(None),
            events: sender,
            client: client_config(),
            next: AtomicU64::new(1),
            config,
        });
        let mut tasks = vec![runtime().spawn(serve(listener, server, shared.clone()))];
        if shared.config.multicast {
            // Another LocalSend may hold the port: announcing still works then.
            if let Ok(socket) = multicast_socket() {
                tasks.push(runtime().spawn(listen_multicast(socket, shared.clone())));
            }
        }
        let node = Node { shared, events, port, tasks };
        node.announce();
        Ok(node)
    }

    /// Events: devices found, offers, files received.
    pub fn events(&self) -> async_channel::Receiver<Event> {
        self.events.clone()
    }

    /// The port the server listens on (the one picked if [`Config::port`] was 0).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// What this node tells others about itself.
    pub fn info(&self) -> &DeviceInfo {
        &self.shared.info
    }

    /// The devices found so far, by name.
    pub fn devices(&self) -> Vec<Device> {
        let mut devices: Vec<Device> = self.shared.devices.lock().map(|d| d.values().cloned().collect()).unwrap_or_default();
        devices.sort_by_cached_key(|d| d.info.alias.to_lowercase());
        devices
    }

    /// Tells the devices nearby that this one is here (they answer).
    pub fn announce(&self) {
        if !self.shared.config.multicast {
            return;
        }
        let message = DeviceInfo { announce: Some(true), ..self.shared.info.clone() };
        runtime().spawn(async move {
            if let Ok(socket) = tokio::net::UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).await
                && let Ok(json) = serde_json::to_vec(&message)
            {
                let _ = socket.send_to(&json, SocketAddr::new(IpAddr::V4(MULTICAST), PORT)).await;
            }
        });
    }

    /// Asks the device at `ip`:`port` who it is (and tells it about this one).
    pub fn register_with(&self, ip: IpAddr, port: u16) -> Result<Device, Error> {
        let shared = self.shared.clone();
        runtime().block_on(async move {
            let target = Device { info: DeviceInfo { port: Some(port), protocol: Some("https".into()), ..shared.info.clone() }, ip };
            let body = serde_json::to_vec(&shared.info).map_err(other)?;
            let (status, reply, certificate) =
                request(&shared, &target, false, "/api/localsend/v2/register", Full::new(Bytes::from(body))).await?;
            if status != StatusCode::OK {
                return Err(Error::Other(format!("HTTP {status}")));
            }
            let mut info: DeviceInfo = serde_json::from_slice(&reply).map_err(other)?;
            // Its fingerprint is the certificate it showed, or it is not who it says.
            if !certificate.is_some_and(|c| c.eq_ignore_ascii_case(&info.fingerprint)) {
                return Err(not_who_it_says(&Device { info, ip }));
            }
            info.port = info.port.or(Some(port));
            info.protocol = info.protocol.or(Some("https".into()));
            shared.found(info, ip).ok_or_else(|| Error::Other("that is this device".into()))
        })
    }

    /// The answer to an offer.
    pub fn answer(&self, offer: u64, accept: bool) {
        if let Some(sender) = self.shared.answers.lock().ok().and_then(|mut a| a.remove(&offer)) {
            let _ = sender.send(accept);
        }
    }

    /// Sends files to `device`; it is asked first. `progress` gets the bytes
    /// sent so far. Returns how many files went.
    pub fn send(&self, device: &Device, files: &[PathBuf], progress: &(dyn Fn(u64) + Send + Sync)) -> Result<usize, Error> {
        let shared = self.shared.clone();
        runtime().block_on(send(shared, device.clone(), files.to_vec(), progress))
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

// ----------------------------------------------------------------------------
// TLS

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn server_config(identity: &Identity) -> io::Result<Arc<rustls::ServerConfig>> {
    let cert = rustls::pki_types::CertificateDer::from(identity.cert_der()?);
    let key = rustls::pki_types::PrivateKeyDer::try_from(pem_body(&identity.key_pem, "PRIVATE KEY")?).map_err(io::Error::other)?;
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(io::Error::other)?;
    Ok(Arc::new(config))
}

/// LocalSend devices use self-signed certificates: any is taken here, its
/// signatures checked – that the device holds its key. Who it is, is
/// `request`'s check: the certificate's SHA-256 must be the fingerprint the
/// device announced.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, signature, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, signature, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn client_config() -> Arc<rustls::ClientConfig> {
    let provider = provider();
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
        .with_no_client_auth();
    Arc::new(config)
}

// ----------------------------------------------------------------------------
// Client side

trait Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Stream for T {}

/// A POST to `device`: status and body of the answer, and over HTTPS the
/// SHA-256 of the certificate it showed. `pinned`: that must be the
/// fingerprint the device announced – else it is not the device it says
/// it is, and nothing is sent. (Registering by address, the fingerprint is
/// not known yet; the caller compares it with the answer.)
async fn request<B>(shared: &Shared, device: &Device, pinned: bool, path_and_query: &str, body: B) -> Result<(StatusCode, Bytes, Option<String>), Error>
where
    B: Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let tcp = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect((device.ip, device.port())))
        .await
        .map_err(|_| Error::Other(format!("{} does not answer", device.info.alias)))?
        .map_err(other)?;
    let (stream, certificate): (Box<dyn Stream>, Option<String>) = if device.https() {
        let connector = tokio_rustls::TlsConnector::from(shared.client.clone());
        let name = rustls::pki_types::ServerName::IpAddress(device.ip.into());
        let tls = connector.connect(name, tcp).await.map_err(other)?;
        let certificate = tls.get_ref().1.peer_certificates().and_then(|certs| certs.first()).map(|cert| hex(&Sha256::digest(cert)));
        if pinned && !certificate.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&device.info.fingerprint)) {
            return Err(not_who_it_says(device));
        }
        (Box::new(tls), certificate)
    } else {
        (Box::new(tcp), None)
    };
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(other)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = Request::post(path_and_query)
        .header(hyper::header::HOST, format!("{}:{}", device.ip, device.port()))
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(body)
        .map_err(other)?;
    let response = sender.send_request(request).await.map_err(other)?;
    let status = response.status();
    let body = message(response.into_body()).await.ok_or_else(|| Error::Other(format!("{} answers too much", device.info.alias)))?;
    Ok((status, body, certificate))
}

fn not_who_it_says(device: &Device) -> Error {
    Error::Other(format!("{} shows another certificate than the one it announced", device.info.alias))
}

/// A file as a request body, read piece by piece.
struct FileBody {
    file: tokio::fs::File,
    buffer: Vec<u8>,
    len: u64,
    sent: Arc<AtomicU64>,
}

impl Body for FileBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = &mut *self;
        let mut read = ReadBuf::new(&mut this.buffer);
        match Pin::new(&mut this.file).poll_read(cx, &mut read) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(err)) => Poll::Ready(Some(Err(err))),
            Poll::Ready(Ok(())) if read.filled().is_empty() => Poll::Ready(None),
            Poll::Ready(Ok(())) => {
                let data = Bytes::copy_from_slice(read.filled());
                this.sent.fetch_add(data.len() as u64, Ordering::Relaxed);
                Poll::Ready(Some(Ok(Frame::data(data))))
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.len)
    }
}

async fn send(shared: Arc<Shared>, device: Device, files: Vec<PathBuf>, progress: &(dyn Fn(u64) + Send + Sync)) -> Result<usize, Error> {
    let mut metas = HashMap::new();
    let mut paths = HashMap::new();
    for path in &files {
        let size = tokio::fs::metadata(path).await.map_err(other)?.len();
        let id = shared.token();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        metas.insert(
            id.clone(),
            FileMeta { id: id.clone(), file_type: mime(&name).into(), file_name: name, size, sha256: None, preview: None },
        );
        paths.insert(id, (path.clone(), size));
    }
    let body = serde_json::to_vec(&PrepareRequest { info: shared.info.clone(), files: metas }).map_err(other)?;
    let (status, reply, _) = request(&shared, &device, true, "/api/localsend/v2/prepare-upload", Full::new(Bytes::from(body))).await?;
    let prepared: PrepareResponse = match status {
        StatusCode::OK => serde_json::from_slice(&reply).map_err(other)?,
        StatusCode::NO_CONTENT => return Ok(0),
        StatusCode::FORBIDDEN => return Err(Error::Declined),
        StatusCode::CONFLICT | StatusCode::TOO_MANY_REQUESTS => return Err(Error::Busy),
        other_status => return Err(Error::Other(format!("HTTP {other_status}"))),
    };
    let sent = Arc::new(AtomicU64::new(0));
    let mut count = 0;
    for (id, token) in &prepared.files {
        let Some((path, size)) = paths.get(id) else { continue };
        let file = tokio::fs::File::open(path).await.map_err(other)?;
        let body = FileBody { file, buffer: vec![0; 64 * 1024], len: *size, sent: sent.clone() };
        let query = format!(
            "/api/localsend/v2/upload?sessionId={}&fileId={}&token={}",
            encode(&prepared.session_id),
            encode(id),
            encode(token)
        );
        // The progress follows the bytes while the upload runs.
        let upload = request(&shared, &device, true, &query, body);
        tokio::pin!(upload);
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        let (status, _, _) = loop {
            tokio::select! {
                result = &mut upload => break result?,
                _ = tick.tick() => progress(sent.load(Ordering::Relaxed)),
            }
        };
        progress(sent.load(Ordering::Relaxed));
        if status != StatusCode::OK {
            return Err(Error::Other(format!("HTTP {status}")));
        }
        count += 1;
    }
    Ok(count)
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], text.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                i += 1;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn mime(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("mp4") => "video/mp4",
        Some("mp3") => "audio/mpeg",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

// ----------------------------------------------------------------------------
// Server side

async fn serve(listener: tokio::net::TcpListener, config: Arc<rustls::ServerConfig>, shared: Arc<Shared>) {
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    loop {
        let Ok((tcp, address)) = listener.accept().await else { continue };
        let (acceptor, shared) = (acceptor.clone(), shared.clone());
        tokio::spawn(async move {
            let Ok(tls) = acceptor.accept(tcp).await else { return };
            let service = hyper::service::service_fn(move |request| handle(shared.clone(), address.ip(), request));
            let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(tls), service).await;
        });
    }
}

fn reply(status: StatusCode, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body.into()));
    *response.status_mut() = status;
    response.headers_mut().insert(hyper::header::CONTENT_TYPE, hyper::header::HeaderValue::from_static("application/json"));
    response
}

fn query(request: &Request<IncomingBody>) -> HashMap<String, String> {
    request
        .uri()
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|pair| pair.split_once('=').map(|(k, v)| (decode(k), decode(v))))
        .collect()
}

async fn handle(shared: Arc<Shared>, from: IpAddr, request: Request<IncomingBody>) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = request.uri().path().to_string();
    let response = match path.as_str() {
        "/api/localsend/v2/info" | "/api/localsend/v1/info" => {
            reply(StatusCode::OK, serde_json::to_vec(&shared.info).unwrap_or_default())
        }
        "/api/localsend/v2/register" | "/api/localsend/v1/register" => {
            let Some(body) = message(request.into_body()).await else { return Ok(reply(StatusCode::PAYLOAD_TOO_LARGE, "")) };
            if let Ok(info) = serde_json::from_slice::<DeviceInfo>(&body) {
                shared.found(info, from);
            }
            let me = DeviceInfo { port: None, protocol: None, ..shared.info.clone() };
            reply(StatusCode::OK, serde_json::to_vec(&me).unwrap_or_default())
        }
        "/api/localsend/v2/prepare-upload" => prepare(&shared, from, request).await,
        "/api/localsend/v2/upload" => upload(&shared, request).await,
        "/api/localsend/v2/cancel" => {
            let had = shared.receiving.lock().ok().and_then(|mut r| r.take());
            if let Some(receiving) = had {
                shared.emit(Event::Finished { files: receiving.done });
            }
            reply(StatusCode::OK, "")
        }
        _ => reply(StatusCode::NOT_FOUND, ""),
    };
    Ok(response)
}

/// A message's body, unless it holds more than [`MAX_MESSAGE`] (or breaks
/// off): what anyone nearby may send is never read whole first.
async fn message(body: impl Body<Data = Bytes, Error = impl Into<Box<dyn std::error::Error + Send + Sync>>>) -> Option<Bytes> {
    http_body_util::Limited::new(body, MAX_MESSAGE).collect().await.ok().map(|b| b.to_bytes())
}

async fn prepare(shared: &Arc<Shared>, from: IpAddr, request: Request<IncomingBody>) -> Response<Full<Bytes>> {
    {
        let mut receiving = shared.receiving.lock().unwrap_or_else(|e| e.into_inner());
        match receiving.as_ref() {
            // The sender of those went (broke off): they end.
            Some(r) if r.active == 0 && r.idle_since.elapsed() >= STALE => {
                let files = r.done;
                *receiving = None;
                shared.emit(Event::Finished { files });
            }
            Some(_) => return reply(StatusCode::CONFLICT, ""),
            None => {}
        }
    }
    let Some(body) = message(request.into_body()).await else { return reply(StatusCode::PAYLOAD_TOO_LARGE, "") };
    let Ok(prepared) = serde_json::from_slice::<PrepareRequest>(&body) else { return reply(StatusCode::BAD_REQUEST, "") };
    shared.found(prepared.info.clone(), from);
    let id = shared.next.fetch_add(1, Ordering::Relaxed);
    let (answer, decision) = oneshot::channel();
    if let Ok(mut answers) = shared.answers.lock() {
        answers.insert(id, answer);
    }
    let mut files: Vec<(String, u64)> = prepared.files.values().map(|f| (f.file_name.clone(), f.size)).collect();
    files.sort();
    shared.emit(Event::Offer(Offer { id, from: prepared.info.clone(), files }));
    let accepted = matches!(tokio::time::timeout(ANSWER_TIME, decision).await, Ok(Ok(true)));
    if let Ok(mut answers) = shared.answers.lock() {
        answers.remove(&id);
    }
    if !accepted {
        return reply(StatusCode::FORBIDDEN, "");
    }
    let session = shared.token();
    let mut tokens = HashMap::new();
    let mut known = HashMap::new();
    for (file_id, meta) in prepared.files {
        let token = shared.token();
        tokens.insert(file_id.clone(), token.clone());
        known.insert(file_id, (meta.file_name, meta.size, token));
    }
    if let Ok(mut receiving) = shared.receiving.lock() {
        *receiving = Some(Receiving {
            id: session.clone(),
            total: known.len(),
            files: known,
            done: 0,
            active: 0,
            idle_since: std::time::Instant::now(),
        });
    }
    let response = PrepareResponse { session_id: session, files: tokens };
    reply(StatusCode::OK, serde_json::to_vec(&response).unwrap_or_default())
}

async fn upload(shared: &Arc<Shared>, request: Request<IncomingBody>) -> Response<Full<Bytes>> {
    let params = query(&request);
    let (Some(session), Some(file_id), Some(token)) = (params.get("sessionId"), params.get("fileId"), params.get("token")) else {
        return reply(StatusCode::FORBIDDEN, "");
    };
    // The file is taken out of those still to come: a second upload with the
    // same id and token finds nothing.
    let (name, size, wanted) = {
        let Ok(mut receiving) = shared.receiving.lock() else { return reply(StatusCode::INTERNAL_SERVER_ERROR, "") };
        let Some(r) = receiving.as_mut().filter(|r| r.id == *session) else { return reply(StatusCode::FORBIDDEN, "") };
        match r.files.remove(file_id) {
            Some((name, size, wanted)) if wanted == *token => {
                r.active += 1;
                (name, size, wanted)
            }
            Some(other) => {
                r.files.insert(file_id.clone(), other);
                return reply(StatusCode::FORBIDDEN, "");
            }
            None => return reply(StatusCode::FORBIDDEN, ""),
        }
    };
    let received = receive_file(&shared.config.download_dir, &name, size, &wanted, request.into_body()).await;
    let finished = {
        let mut receiving = shared.receiving.lock().unwrap_or_else(|e| e.into_inner());
        let Some(r) = receiving.as_mut().filter(|r| r.id == *session) else {
            // Cancelled meanwhile.
            return match received {
                Ok(path) => {
                    shared.emit(Event::Received { path, size });
                    reply(StatusCode::OK, "")
                }
                Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, ""),
            };
        };
        r.active = r.active.saturating_sub(1);
        r.idle_since = std::time::Instant::now();
        match &received {
            Ok(_) => r.done += 1,
            // Failed: the file may come again (its own .part is gone).
            Err(_) => {
                r.files.insert(file_id.clone(), (name, size, wanted));
            }
        }
        let finished = (r.done >= r.total).then_some(r.done);
        if finished.is_some() {
            *receiving = None;
        }
        finished
    };
    let status = match received {
        Ok(path) => {
            shared.emit(Event::Received { path, size });
            StatusCode::OK
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    if let Some(files) = finished {
        shared.emit(Event::Finished { files });
    }
    reply(status, "")
}

/// Receives one file of `size` bytes into `dir`, named after `name`: it is
/// written to a `.part` file of its own and only then given a free name,
/// never replacing a file. On a failure only that `.part` file is removed.
async fn receive_file(dir: &Path, name: &str, size: u64, token: &str, body: IncomingBody) -> io::Result<PathBuf> {
    tokio::fs::create_dir_all(dir).await?;
    let safe = platzwart_names::local_name(name.rsplit(['/', '\\']).next().unwrap_or_default()).unwrap_or_else(|| "datei".into());
    let part = dir.join(format!("{safe}.{}.part", &token[..token.len().min(8)]));
    let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&part).await?;
    // From here on the .part file is ours.
    let written = write_body(body, &mut file, size).await;
    drop(file);
    let placed = match written {
        Ok(()) => place(&part, dir, name),
        Err(err) => Err(err),
    };
    if placed.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    placed
}

/// Writes the body to `file`; more or fewer bytes than `size` (what the
/// sender announced) is an error.
async fn write_body(mut body: IncomingBody, file: &mut tokio::fs::File, size: u64) -> io::Result<()> {
    let mut written = 0u64;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(io::Error::other)?;
        if let Some(data) = frame.data_ref() {
            written += data.len() as u64;
            if written > size {
                return Err(io::Error::other(format!("more than the {size} bytes announced")));
            }
            file.write_all(data).await?;
        }
    }
    if written != size {
        return Err(io::Error::other(format!("{written} of the {size} bytes announced")));
    }
    file.flush().await
}

/// Gives the received `part` its name in `dir`: a free one after `name`,
/// never replacing a file – a hard link fails where the name is taken (on
/// a drive without links: a rename, after a check).
fn place(part: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    for _ in 0..8 {
        let path = free_path(dir, name);
        match std::fs::hard_link(part, &path) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(path);
            }
            // Taken in the meantime: the next free name.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) if !path.exists() => {
                std::fs::rename(part, &path)?;
                return Ok(path);
            }
            Err(_) => continue,
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("no free name for {name}")))
}

/// `dir/name`, or `name (2)` and so on where that is taken; the name loses
/// any folders in it and is made a local name ([`platzwart_names::local_name`]).
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let name = name.rsplit(['/', '\\']).next().and_then(platzwart_names::local_name).unwrap_or_else(|| "datei".into());
    let first = dir.join(&name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name.to_string(), String::new()),
    };
    (2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).unwrap_or(first)
}

// ----------------------------------------------------------------------------
// Multicast

fn multicast_socket() -> io::Result<tokio::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT).into())?;
    socket.join_multicast_v4(&MULTICAST, &Ipv4Addr::UNSPECIFIED)?;
    socket.set_nonblocking(true)?;
    let _guard = runtime().enter();
    tokio::net::UdpSocket::from_std(socket.into())
}

async fn listen_multicast(socket: tokio::net::UdpSocket, shared: Arc<Shared>) {
    let mut buffer = vec![0u8; 8192];
    loop {
        let Ok((n, from)) = socket.recv_from(&mut buffer).await else { continue };
        let Ok(info) = serde_json::from_slice::<DeviceInfo>(&buffer[..n]) else { continue };
        let announce = info.announce == Some(true);
        let Some(device) = shared.found(info, from.ip()) else { continue };
        if announce {
            // Answer by registering there; else by multicast.
            let shared = shared.clone();
            tokio::spawn(async move {
                let body = serde_json::to_vec(&shared.info).unwrap_or_default();
                let registered = request(&shared, &device, true, "/api/localsend/v2/register", Full::new(Bytes::from(body))).await;
                if registered.is_err() {
                    let answer = DeviceInfo { announce: Some(false), ..shared.info.clone() };
                    if let (Ok(socket), Ok(json)) = (
                        tokio::net::UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).await,
                        serde_json::to_vec(&answer),
                    ) {
                        let _ = socket.send_to(&json, SocketAddr::new(IpAddr::V4(MULTICAST), PORT)).await;
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, Error, Event, Identity, Node, base64_decode, decode, encode, free_path};
    use bytes::Bytes;
    use http_body_util::Full;
    use std::net::{IpAddr, Ipv4Addr};

    fn node(alias: &str, downloads: &std::path::Path) -> Node {
        Node::start(Config {
            alias: alias.into(),
            identity: Identity::generate().unwrap(),
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            multicast: false,
            download_dir: downloads.to_path_buf(),
        })
        .unwrap()
    }

    #[test]
    fn small_pieces() {
        assert_eq!(base64_decode("SGFsbG8=").unwrap(), b"Hallo");
        assert_eq!(base64_decode("SGFsbG8h").unwrap(), b"Hallo!");
        assert_eq!(decode(&encode("a b/ä")), "a b/ä");
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(free_path(dir.path(), "../x.txt"), dir.path().join("x.txt"));
        std::fs::write(dir.path().join("x.txt"), "").unwrap();
        assert_eq!(free_path(dir.path(), "x.txt"), dir.path().join("x (2).txt"));
        assert_eq!(free_path(dir.path(), "C:boot.ini"), dir.path().join("C_boot.ini"));
        assert_eq!(free_path(dir.path(), "a.txt:stream"), dir.path().join("a.txt_stream"));
        assert_eq!(free_path(dir.path(), "CON"), dir.path().join("_CON"));
        assert_eq!(free_path(dir.path(), "x/.."), dir.path().join("datei"));
        let identity = Identity::generate().unwrap();
        assert_eq!(identity.fingerprint().unwrap().len(), 64);
    }

    /// Two nodes on this computer (127.0.0.1, no multicast): they find each
    /// other by registering; files offered are asked about, declined once,
    /// then accepted and arrive (a name taken gets a number).
    #[test]
    fn send_and_receive() {
        let dir = tempfile::tempdir().unwrap();
        let (inbox_a, inbox_b) = (dir.path().join("a"), dir.path().join("b"));
        let (a, b) = (node("Laptop", &inbox_a), node("Telefon", &inbox_b));
        let found = a.register_with(IpAddr::V4(Ipv4Addr::LOCALHOST), b.port()).unwrap();
        assert_eq!(found.info.alias, "Telefon");
        assert_eq!(found.info.fingerprint, b.info().fingerprint);
        // B learnt about A from the registration.
        let events_b = b.events();
        assert!(matches!(events_b.recv_blocking().unwrap(), Event::Device(d) if d.info.alias == "Laptop"));

        let files = [dir.path().join("bild.png"), dir.path().join("notiz.txt")];
        std::fs::write(&files[0], vec![7u8; 300_000]).unwrap();
        std::fs::write(&files[1], "Hallo").unwrap();
        std::fs::create_dir_all(&inbox_b).unwrap();
        std::fs::write(inbox_b.join("notiz.txt"), "alt").unwrap();

        // Declined.
        let sending = std::thread::spawn({
            let (found, files) = (found.clone(), files.clone());
            let a = std::sync::Arc::new(a);
            let sender = a.clone();
            move || (sender.send(&found, &files, &|_| {}), a)
        });
        let offer = match events_b.recv_blocking().unwrap() {
            Event::Offer(offer) => offer,
            other => panic!("{other:?}"),
        };
        assert_eq!(offer.from.alias, "Laptop");
        assert_eq!(offer.files, [("bild.png".to_string(), 300_000), ("notiz.txt".to_string(), 5)]);
        b.answer(offer.id, false);
        let (result, a) = sending.join().unwrap();
        assert_eq!(result, Err(Error::Declined));

        // Accepted.
        let sending = std::thread::spawn({
            let (found, files, a) = (found.clone(), files.clone(), a.clone());
            move || a.send(&found, &files, &|_| {})
        });
        let offer = match events_b.recv_blocking().unwrap() {
            Event::Offer(offer) => offer,
            other => panic!("{other:?}"),
        };
        b.answer(offer.id, true);
        assert_eq!(sending.join().unwrap(), Ok(2));
        let mut received = Vec::new();
        loop {
            match events_b.recv_blocking().unwrap() {
                Event::Received { path, size } => received.push((path.file_name().unwrap().to_string_lossy().into_owned(), size)),
                Event::Finished { files } => {
                    assert_eq!(files, 2);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        received.sort();
        assert_eq!(received, [("bild.png".to_string(), 300_000), ("notiz (2).txt".to_string(), 5)]);
        assert_eq!(std::fs::read_to_string(inbox_b.join("notiz (2).txt")).unwrap(), "Hallo");
        assert_eq!(std::fs::read_to_string(inbox_b.join("notiz.txt")).unwrap(), "alt");
    }

    /// A device whose certificate is not the one it announced is not who it
    /// says: nothing is offered to it, let alone sent.
    #[test]
    fn an_impostor_gets_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (node("Laptop", &dir.path().join("a")), node("Telefon", &dir.path().join("b")));
        let found = a.register_with(IpAddr::V4(Ipv4Addr::LOCALHOST), b.port()).unwrap();
        let events_b = b.events();
        assert!(matches!(events_b.recv_blocking().unwrap(), Event::Device(_)));
        let file = dir.path().join("geheim.txt");
        std::fs::write(&file, "geheim").unwrap();

        let impostor = super::Device { info: super::DeviceInfo { fingerprint: "ab".repeat(32), ..found.info.clone() }, ip: found.ip };
        let a = std::sync::Arc::new(a);
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn({
            let (a, file) = (a.clone(), file.clone());
            move || done.send(a.send(&impostor, &[file], &|_| {}))
        });
        let refused = result.recv_timeout(std::time::Duration::from_secs(5)).expect("refused at once, not asked about");
        assert!(matches!(refused, Err(Error::Other(_))), "{refused:?}");
        assert!(events_b.try_recv().is_err(), "no offer reached it");
        // The device itself still gets it.
        let sending = std::thread::spawn(move || a.send(&found, &[file], &|_| {}));
        let Event::Offer(offer) = events_b.recv_blocking().unwrap() else { panic!("an offer") };
        b.answer(offer.id, true);
        assert_eq!(sending.join().unwrap(), Ok(1));
    }

    /// What anyone nearby sends is refused unread beyond the limit; the
    /// node goes on.
    #[test]
    fn messages_too_large_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (node("Laptop", &dir.path().join("a")), node("Telefon", &dir.path().join("b")));
        let found = a.register_with(IpAddr::V4(Ipv4Addr::LOCALHOST), b.port()).unwrap();
        let huge = Full::new(Bytes::from(vec![b' '; super::MAX_MESSAGE + 1]));
        for path in ["/api/localsend/v2/register", "/api/localsend/v2/prepare-upload"] {
            let (status, _, _) = super::runtime().block_on(super::request(&a.shared, &found, true, path, huge.clone())).unwrap();
            assert_eq!(status, hyper::StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        }
        assert!(a.register_with(IpAddr::V4(Ipv4Addr::LOCALHOST), b.port()).is_ok());
    }

    /// Files accepted, then the sender went without sending any: after a
    /// while the next offer is asked about again (until then: busy).
    #[test]
    fn a_sender_gone_frees_the_receiver() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (node("Laptop", &dir.path().join("a")), node("Telefon", &dir.path().join("b")));
        let found = a.register_with(IpAddr::V4(Ipv4Addr::LOCALHOST), b.port()).unwrap();
        let events_b = b.events();
        assert!(matches!(events_b.recv_blocking().unwrap(), Event::Device(_)));
        let file = dir.path().join("bild.png");
        std::fs::write(&file, "png").unwrap();
        let a = std::sync::Arc::new(a);

        // Offered and accepted, never uploaded.
        let meta = super::FileMeta {
            id: "1".into(),
            file_name: "bild.png".into(),
            size: 3,
            file_type: "image/png".into(),
            sha256: None,
            preview: None,
        };
        let prepare = super::PrepareRequest { info: a.info().clone(), files: [("1".to_string(), meta)].into() };
        let body = Full::new(Bytes::from(serde_json::to_vec(&prepare).unwrap()));
        let gone = std::thread::spawn({
            let (a, found) = (a.clone(), found.clone());
            move || super::runtime().block_on(super::request(&a.shared, &found, true, "/api/localsend/v2/prepare-upload", body)).unwrap().0
        });
        let Event::Offer(offer) = events_b.recv_blocking().unwrap() else { panic!("an offer") };
        b.answer(offer.id, true);
        assert_eq!(gone.join().unwrap(), hyper::StatusCode::OK);

        assert_eq!(a.send(&found, std::slice::from_ref(&file), &|_| {}), Err(Error::Busy));
        std::thread::sleep(super::STALE + std::time::Duration::from_millis(100));
        let sending = std::thread::spawn({
            let a = a.clone();
            move || a.send(&found, &[file], &|_| {})
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let first = loop {
            match events_b.try_recv() {
                Ok(event) => break event,
                Err(_) if std::time::Instant::now() < until => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(_) => panic!("still busy: the files accepted before never end"),
            }
        };
        assert!(matches!(first, Event::Finished { files: 0 }), "the ones before end");
        let Event::Offer(offer) = events_b.recv_blocking().unwrap() else { panic!("an offer") };
        b.answer(offer.id, true);
        assert_eq!(sending.join().unwrap(), Ok(1));
    }
}
