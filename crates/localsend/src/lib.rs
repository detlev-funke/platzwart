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

pub const PORT: u16 = 53317;
const MULTICAST: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
const VERSION: &str = "2.1";
/// How long a request waits for the user's answer.
const ANSWER_TIME: Duration = Duration::from_secs(120);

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub alias: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub device_model: Option<String>,
    #[serde(default)]
    pub device_type: Option<String>,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default)]
    pub download: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announce: Option<bool>,
}

/// A device found nearby.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub info: DeviceInfo,
    pub ip: IpAddr,
}

impl Device {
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
    pub cert_pem: String,
    pub key_pem: String,
}

impl Identity {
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
    pub id: u64,
    pub from: DeviceInfo,
    /// Names and sizes.
    pub files: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A device was found (or announced itself again).
    Device(Device),
    /// Files are offered: answer with [`Node::answer`].
    Offer(Offer),
    /// A file arrived.
    Received { path: PathBuf, size: u64 },
    /// All files of an offer arrived (or the sender stopped).
    Finished { files: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The receiver said no.
    Declined,
    /// The receiver is busy with another transfer.
    Busy,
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

#[derive(Debug, Clone)]
pub struct Config {
    /// The name others see.
    pub alias: String,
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
    /// File id → (name, size, token).
    files: HashMap<String, (String, u64, String)>,
    done: usize,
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

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.shared.info
    }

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
            let (status, reply) = request(&shared, &target, "/api/localsend/v2/register", Full::new(Bytes::from(body))).await?;
            if status != StatusCode::OK {
                return Err(Error::Other(format!("HTTP {status}")));
            }
            let mut info: DeviceInfo = serde_json::from_slice(&reply).map_err(other)?;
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

/// LocalSend devices use self-signed certificates: any is taken (the
/// fingerprint they announced is the check).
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

/// A POST to `device`: status and body of the answer.
async fn request<B>(shared: &Shared, device: &Device, path_and_query: &str, body: B) -> Result<(StatusCode, Bytes), Error>
where
    B: Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let tcp = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect((device.ip, device.port())))
        .await
        .map_err(|_| Error::Other(format!("{} does not answer", device.info.alias)))?
        .map_err(other)?;
    let stream: Box<dyn Stream> = if device.https() {
        let connector = tokio_rustls::TlsConnector::from(shared.client.clone());
        let name = rustls::pki_types::ServerName::IpAddress(device.ip.into());
        Box::new(connector.connect(name, tcp).await.map_err(other)?)
    } else {
        Box::new(tcp)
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
    let body = response.into_body().collect().await.map_err(other)?.to_bytes();
    Ok((status, body))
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
    let (status, reply) = request(&shared, &device, "/api/localsend/v2/prepare-upload", Full::new(Bytes::from(body))).await?;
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
        let upload = request(&shared, &device, &query, body);
        tokio::pin!(upload);
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        let (status, _) = loop {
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
            let body = request.into_body().collect().await.map(|b| b.to_bytes()).unwrap_or_default();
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

async fn prepare(shared: &Arc<Shared>, from: IpAddr, request: Request<IncomingBody>) -> Response<Full<Bytes>> {
    if shared.receiving.lock().is_ok_and(|r| r.is_some()) {
        return reply(StatusCode::CONFLICT, "");
    }
    let body = request.into_body().collect().await.map(|b| b.to_bytes()).unwrap_or_default();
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
        *receiving = Some(Receiving { id: session.clone(), files: known, done: 0 });
    }
    let response = PrepareResponse { session_id: session, files: tokens };
    reply(StatusCode::OK, serde_json::to_vec(&response).unwrap_or_default())
}

async fn upload(shared: &Arc<Shared>, request: Request<IncomingBody>) -> Response<Full<Bytes>> {
    let params = query(&request);
    let (session, file_id, token) = (params.get("sessionId"), params.get("fileId"), params.get("token"));
    let name = {
        let Ok(receiving) = shared.receiving.lock() else { return reply(StatusCode::INTERNAL_SERVER_ERROR, "") };
        match (receiving.as_ref(), session, file_id, token) {
            (Some(r), Some(s), Some(f), Some(t)) if &r.id == s => match r.files.get(f) {
                Some((name, _, wanted)) if wanted == t => name.clone(),
                _ => return reply(StatusCode::FORBIDDEN, ""),
            },
            _ => return reply(StatusCode::FORBIDDEN, ""),
        }
    };
    let path = free_path(&shared.config.download_dir, &name);
    let written = write_body(request.into_body(), &path).await;
    match written {
        Ok(size) => {
            shared.emit(Event::Received { path, size });
            let finished = {
                let mut receiving = shared.receiving.lock().unwrap_or_else(|e| e.into_inner());
                match receiving.as_mut() {
                    Some(r) => {
                        r.done += 1;
                        (r.done >= r.files.len()).then_some(r.done)
                    }
                    None => None,
                }
            };
            if let Some(files) = finished {
                if let Ok(mut receiving) = shared.receiving.lock() {
                    *receiving = None;
                }
                shared.emit(Event::Finished { files });
            }
            reply(StatusCode::OK, "")
        }
        Err(_) => {
            let _ = tokio::fs::remove_file(&path).await;
            reply(StatusCode::INTERNAL_SERVER_ERROR, "")
        }
    }
}

async fn write_body(mut body: IncomingBody, path: &Path) -> io::Result<u64> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(path).await?;
    let mut size = 0u64;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(io::Error::other)?;
        if let Some(data) = frame.data_ref() {
            file.write_all(data).await?;
            size += data.len() as u64;
        }
    }
    file.flush().await?;
    Ok(size)
}

/// `dir/name`, or `name (2)` and so on where that is taken; the name loses
/// any folders in it.
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let name = name.rsplit(['/', '\\']).next().filter(|n| !n.is_empty() && *n != "." && *n != "..").unwrap_or("datei");
    let first = dir.join(name);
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
                let registered = request(&shared, &device, "/api/localsend/v2/register", Full::new(Bytes::from(body))).await;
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
}
